//! The Folders panel (F7, the left side of the Library): the catalog's folders as a
//! tree with photo counts, favourites pinned on top, colour labels, and folders that are
//! no longer on disk marked missing, with Find Missing Folder to relink them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui::{self, pos2, vec2, Color32, FontId, Rect, RichText, Sense, Stroke};
use lumen_catalog::{ColorLabel, FolderInfo};

use super::library::plural;
use super::{label_color, LumenApp};
use crate::theme;
use crate::widgets;

const ROW_H: f32 = 22.0;
const INDENT: f32 = 14.0;
const MISSING: Color32 = Color32::from_rgb(230, 120, 90);

/// What a click or a folder's menu asked for.
enum FolderCmd {
    Open(PathBuf),
    Fold(PathBuf),
    Favorite(PathBuf, bool),
    Label(PathBuf, ColorLabel),
    Explorer(PathBuf),
    FindMissing(PathBuf),
    Refresh,
    AddFolder,
}

/// The folder tree: each folder's parent is its nearest ancestor that is also a catalog
/// folder; folders without one are roots. Indices into `folders` (sorted by path).
pub(super) fn tree(folders: &[FolderInfo]) -> (Vec<usize>, HashMap<usize, Vec<usize>>) {
    let index: HashMap<&Path, usize> = folders.iter().enumerate().map(|(i, f)| (f.path.as_path(), i)).collect();
    let mut roots = Vec::new();
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    for (i, f) in folders.iter().enumerate() {
        match f.path.ancestors().skip(1).find_map(|a| index.get(a).copied()) {
            Some(p) => children.entry(p).or_default().push(i),
            None => roots.push(i),
        }
    }
    (roots, children)
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string_lossy().into_owned())
}

impl LumenApp {
    /// The panel itself.
    pub(super) fn folders_panel(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        let mut cmd = None;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Folders").size(14.0).strong().color(theme::text()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("+").size(15.0)).frame(false)).on_hover_text("Add a Folder… (Ctrl+O)").clicked() {
                    cmd = Some(FolderCmd::AddFolder);
                }
                if ui.add(egui::Button::new(RichText::new("↻").size(14.0)).frame(false)).on_hover_text("Check the folders on disk again").clicked() {
                    cmd = Some(FolderCmd::Refresh);
                }
            });
        });
        ui.add_space(2.0);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if self.lib.folders.is_empty() {
                widgets::dim_text(ui, "No folders yet: add one with + or import photos.");
                return;
            }
            let favs: Vec<usize> = (0..self.lib.folders.len()).filter(|&i| self.lib.folders[i].favorite).collect();
            if !favs.is_empty() {
                widgets::dim_text(ui, "Favorites");
                for i in favs {
                    if let Some(c) = self.folder_row(ui, i, 0, None) {
                        cmd = Some(c);
                    }
                }
                ui.add_space(8.0);
                widgets::dim_text(ui, "All Folders");
            }
            let (roots, children) = tree(&self.lib.folders);
            // Depth-first, skipping the inside of folded folders.
            let mut stack: Vec<(usize, usize)> = roots.iter().rev().map(|&r| (r, 0)).collect();
            while let Some((i, depth)) = stack.pop() {
                let kids = children.get(&i);
                let folded = self.lib.folded.contains(&self.lib.folders[i].path);
                if let Some(c) = self.folder_row(ui, i, depth, kids.map(|k| (k.len(), folded))) {
                    cmd = Some(c);
                }
                if let Some(k) = kids.filter(|_| !folded) {
                    stack.extend(k.iter().rev().map(|&c| (c, depth + 1)));
                }
            }
            let missing = self.lib.missing.len();
            if missing > 0 {
                ui.add_space(8.0);
                ui.label(RichText::new(format!("{missing} folder{} not found on disk: right-click one to find it", plural(missing))).size(11.0).color(MISSING));
            }
        });
        if let Some(c) = cmd {
            self.run_folder_cmd(ctx, c);
        }
    }

    /// One folder's row. `kids`: (number of subfolders, folded) if it has any.
    fn folder_row(&self, ui: &mut egui::Ui, i: usize, depth: usize, kids: Option<(usize, bool)>) -> Option<FolderCmd> {
        let f = &self.lib.folders[i];
        let missing = self.lib.missing.contains(&f.path);
        let here = self.shown.is_none() && self.folder.as_deref() == Some(f.path.as_path());
        let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
        let resp = resp.on_hover_text(if missing { format!("{} (not found on disk)", f.path.display()) } else { f.path.display().to_string() });
        let p = ui.painter_at(rect);
        if here {
            p.rect_filled(rect, 5.0, theme::ACCENT.gamma_multiply(0.45));
        } else if resp.hovered() {
            p.rect_filled(rect, 5.0, Color32::from_white_alpha(14));
        }
        let mut x = rect.left() + 4.0 + depth as f32 * INDENT;
        let cy = rect.center().y;
        // Disclosure triangle.
        let tri = Rect::from_center_size(pos2(x + 5.0, cy), vec2(12.0, ROW_H));
        if let Some((_, folded)) = kids {
            let c = theme::text_dim();
            let pts = if folded {
                vec![pos2(x + 3.0, cy - 4.0), pos2(x + 8.0, cy), pos2(x + 3.0, cy + 4.0)]
            } else {
                vec![pos2(x + 1.0, cy - 2.5), pos2(x + 9.0, cy - 2.5), pos2(x + 5.0, cy + 2.5)]
            };
            p.add(egui::Shape::convex_polygon(pts, c, Stroke::NONE));
        }
        x += 14.0;
        // Folder icon, then the colour label.
        widgets::paint_icon(&p, Rect::from_center_size(pos2(x + 6.0, cy), vec2(13.0, 13.0)), widgets::Icon::Folder, if missing { MISSING } else { theme::text_dim() });
        x += 16.0;
        if let Some(c) = label_color(f.label) {
            p.circle_filled(pos2(x + 3.0, cy), 3.5, c);
            x += 10.0;
        }
        let name_col = if missing { MISSING } else if here { theme::ui(Color32::WHITE) } else { theme::text() };
        let count = if missing { "?".to_string() } else { f.count.to_string() };
        let count_g = p.layout_no_wrap(count, FontId::proportional(11.0), theme::text_dim());
        let right = rect.right() - 6.0 - count_g.size().x;
        let name = p.layout(name_of(&f.path), FontId::proportional(13.0), name_col, (right - x - 6.0).max(10.0));
        let name_row = name.rows.first().map(|r| r.size.y).unwrap_or(14.0);
        p.with_clip_rect(Rect::from_min_max(pos2(x, rect.top()), pos2(right - 4.0, rect.bottom()))).galley(pos2(x, cy - name_row / 2.0), name, name_col);
        p.galley(pos2(right, cy - count_g.size().y / 2.0), count_g, theme::text_dim());

        let mut out = None;
        if resp.clicked() {
            let on_triangle = kids.is_some() && resp.interact_pointer_pos().is_some_and(|q| tri.contains(q));
            out = Some(if on_triangle {
                FolderCmd::Fold(f.path.clone())
            } else if missing {
                FolderCmd::FindMissing(f.path.clone())
            } else {
                FolderCmd::Open(f.path.clone())
            });
        }
        if resp.double_clicked() && kids.is_some() {
            out = Some(FolderCmd::Fold(f.path.clone()));
        }
        resp.context_menu(|ui| {
            ui.set_min_width(210.0);
            if missing {
                ui.label(RichText::new("This folder isn't on disk any more").size(12.0).color(MISSING));
                if ui.button("Find Missing Folder…").clicked() {
                    out = Some(FolderCmd::FindMissing(f.path.clone()));
                    ui.close();
                }
                ui.separator();
            } else if ui.button("Open").clicked() {
                out = Some(FolderCmd::Open(f.path.clone()));
                ui.close();
            }
            if ui.button(if f.favorite { "Remove from Favorites" } else { "Add to Favorites" }).clicked() {
                out = Some(FolderCmd::Favorite(f.path.clone(), !f.favorite));
                ui.close();
            }
            ui.menu_button("Color Label", |ui| {
                for (l, name) in [(ColorLabel::Red, "Red"), (ColorLabel::Yellow, "Yellow"), (ColorLabel::Green, "Green"), (ColorLabel::Blue, "Blue"), (ColorLabel::Purple, "Purple"), (ColorLabel::None, "None")] {
                    if ui.add(egui::Button::selectable(f.label == l, name)).clicked() {
                        out = Some(FolderCmd::Label(f.path.clone(), l));
                        ui.close();
                    }
                }
            });
            if !missing {
                if ui.button("Show in Explorer").clicked() {
                    out = Some(FolderCmd::Explorer(f.path.clone()));
                    ui.close();
                }
                if ui.button("Relink to Another Folder…").on_hover_text("For a folder that was moved or renamed outside Lumen").clicked() {
                    out = Some(FolderCmd::FindMissing(f.path.clone()));
                    ui.close();
                }
            }
            if let Some((n, folded)) = kids {
                if ui.button(if folded { format!("Show {n} Subfolder{}", plural(n)) } else { "Fold Subfolders".to_string() }).clicked() {
                    out = Some(FolderCmd::Fold(f.path.clone()));
                    ui.close();
                }
            }
        });
        out
    }

    fn run_folder_cmd(&mut self, ctx: &egui::Context, c: FolderCmd) {
        match c {
            FolderCmd::Open(p) => {
                if Some(&p) != self.folder.as_ref() || self.shown.is_some() {
                    self.open_folder(ctx, p);
                } else if self.view != super::View::Grid {
                    self.apply(ctx, super::Action::Grid);
                }
            }
            FolderCmd::Fold(p) => {
                if !self.lib.folded.remove(&p) {
                    self.lib.folded.insert(p);
                }
            }
            FolderCmd::Favorite(p, on) => {
                let _ = self.catalog.set_folder_favorite(&p, on);
                self.lib.reload_folders(&self.catalog);
                self.status = if on { format!("{} is a favorite folder", name_of(&p)) } else { format!("{} is no longer a favorite", name_of(&p)) };
            }
            FolderCmd::Label(p, l) => {
                let _ = self.catalog.set_folder_label(&p, l);
                self.lib.reload_folders(&self.catalog);
            }
            FolderCmd::Explorer(p) => {
                let _ = std::process::Command::new("explorer").arg(&p).spawn();
            }
            FolderCmd::FindMissing(p) => self.find_missing_folder(ctx, &p),
            FolderCmd::Refresh => {
                self.lib.reload_folders(&self.catalog);
                let n = self.lib.missing.len();
                self.status = if n == 0 { "All folders are where they should be".into() } else { format!("{n} folder{} not found on disk", plural(n)) };
            }
            FolderCmd::AddFolder => self.apply(ctx, super::Action::OpenFolder),
        }
    }

    /// Find Missing Folder: asks where the folder is now and points its photos (and those
    /// of its subfolders) there. Marks, edits, keywords and collections stay.
    fn find_missing_folder(&mut self, ctx: &egui::Context, old: &Path) {
        let mut dialog = rfd::FileDialog::new().set_title(format!("Where is the folder \"{}\" now?", name_of(old)));
        if let Some(start) = old.ancestors().skip(1).find(|a| a.is_dir()) {
            dialog = dialog.set_directory(start);
        }
        let Some(new) = dialog.pick_folder() else { return };
        let new = std::path::absolute(&new).unwrap_or(new);
        if new == old {
            return;
        }
        // Warn if the chosen folder holds none of the photos.
        let sample: Vec<String> = self
            .catalog
            .images_in_folder(old)
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.id > 0)
            .take(20)
            .map(|r| r.file_name)
            .collect();
        if !sample.is_empty() && !sample.iter().any(|n| new.join(n).is_file()) {
            self.status = format!("None of the photos of {} are in {}: nothing changed", name_of(old), new.display());
            return;
        }
        match self.catalog.relink_folder(old, &new) {
            Ok(n) => {
                self.lib.reload_folders(&self.catalog);
                let was_open = self.folder.as_deref().is_some_and(|f| f.starts_with(old));
                if was_open {
                    let rest = self.folder.as_deref().and_then(|f| f.strip_prefix(old).ok()).map(Path::to_path_buf).unwrap_or_default();
                    self.open_folder(ctx, new.join(rest));
                } else if self.shown.is_some() {
                    let pos = self.selected_pos().unwrap_or(0);
                    self.reload_records_keep(pos);
                }
                self.status = format!("Found {}: {n} photo{} now point to {}", name_of(old), plural(n), new.display());
            }
            Err(e) => self.status = format!("Couldn't relink (is that folder already in the catalog?): {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(p: &str) -> FolderInfo {
        FolderInfo { path: PathBuf::from(p), count: 1, favorite: false, label: ColorLabel::None }
    }

    #[test]
    fn folder_tree() {
        let f = [info("C:/a"), info("C:/a/b"), info("C:/a/b/c"), info("C:/a/x/y"), info("D:/z")];
        let (roots, kids) = tree(&f);
        assert_eq!(roots, vec![0, 4]);
        // y's nearest catalog ancestor is a (x isn't in the catalog).
        assert_eq!(kids[&0], vec![1, 3]);
        assert_eq!(kids[&1], vec![2]);
        assert!(!kids.contains_key(&4));
    }
}
