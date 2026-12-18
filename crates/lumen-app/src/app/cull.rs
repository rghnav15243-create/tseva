//! Assisted culling: background analysis, burst groups, and the Cull view.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense};
use lumen_catalog::Flag;
use lumen_cull::{Analysis, GroupParams, Verdict};

use super::{LumenApp, View};

pub(super) struct AnalyzeJob {
    rx: Receiver<(i64, Result<Analysis, String>)>,
    cancel: Arc<AtomicBool>,
    pub(super) done: usize,
    pub(super) total: usize,
}

impl Drop for AnalyzeJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A burst: record indices in shooting order, with a verdict for each.
pub(super) struct Group {
    pub(super) members: Vec<usize>,
    pub(super) verdicts: Vec<Verdict>,
}

impl LumenApp {
    /// The "Choose best photos" button: analyses whatever isn't analysed yet, then shows
    /// only the best photos.
    pub(super) fn choose_best(&mut self) {
        if self.analyzer.is_some() {
            return;
        }
        self.start_analysis();
        if self.analyzer.is_some() {
            self.show_best_when_done = true;
            self.status = "Choosing the best photos…".into();
        } else {
            self.show_best();
        }
    }

    fn show_best(&mut self) {
        self.show_best_when_done = false;
        self.recompute_groups();
        self.best_only = true;
        let pos = self.selected_pos().unwrap_or(0);
        self.rebuild_visible(pos);
        self.scroll_to_selected = true;
        let bursts = self.groups.iter().filter(|g| g.members.len() > 1).count();
        let closed = self.analyses.values().filter(|a| a.eyes_closed > 0).count();
        self.status = format!("Best of {bursts} bursts · {closed} with eyes closed · turn off Best only to see all");
    }

    /// Measures every photo in the folder that has no stored analysis yet.
    pub(super) fn start_analysis(&mut self) {
        let todo: Vec<(i64, std::path::PathBuf)> = self
            .records
            .iter()
            .filter(|r| r.id > 0 && !r.is_video() && !self.analyses.contains_key(&r.id)) // not virtual copies or videos
            .map(|r| (r.id, r.path.clone()))
            .collect();
        self.analyzer = None; // cancels a previous job
        if todo.is_empty() {
            return;
        }
        let total = todo.len();
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(Mutex::new(todo));
        let next = Arc::new(AtomicUsize::new(0));
        // Half the cores: thumbnails and previews keep priority.
        let threads = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) / 2).max(1);
        for _ in 0..threads {
            let (tx, cancel, queue, next, ctx) = (tx.clone(), cancel.clone(), queue.clone(), next.clone(), self.ctx.clone());
            let models = self.models.clone();
            std::thread::spawn(move || loop {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some((id, path)) = queue.lock().unwrap().get(i).cloned() else { return };
                let m = models.wait().clone();
                let res = lumen_cull::analyze_file(&path, m.as_deref()).map_err(|e| e.to_string());
                if tx.send((id, res)).is_err() {
                    return;
                }
                ctx.request_repaint();
            });
        }
        self.analyzer = Some(AnalyzeJob { rx, cancel, done: 0, total });
    }

    pub(super) fn poll_analysis(&mut self) {
        let Some(job) = &mut self.analyzer else { return };
        let results: Vec<_> = job.rx.try_iter().collect();
        job.done += results.len();
        let finished = job.done >= job.total;
        for (id, res) in results {
            match res {
                Ok(a) => {
                    let _ = self.catalog.save_analysis(id, &a);
                    self.analyses.insert(id, a);
                }
                Err(e) => {
                    self.failed.insert(id, e);
                }
            }
            self.groups_dirty = true;
        }
        if finished {
            self.analyzer = None;
            if self.show_best_when_done {
                self.show_best();
            }
        }
    }

    pub(super) fn recompute_groups(&mut self) {
        if !self.groups_dirty {
            return;
        }
        self.groups_dirty = false;
        let analysed: Vec<usize> = (0..self.records.len()).filter(|&i| self.analyses.contains_key(&self.records[i].id)).collect();
        let items: Vec<(i64, &[u8; lumen_cull::LOOK_LEN])> = analysed
            .iter()
            .map(|&i| (self.records[i].capture_time, &self.analyses[&self.records[i].id].look))
            .collect();
        let ranges = lumen_cull::group(&items, GroupParams::default());
        self.groups = ranges
            .into_iter()
            .map(|range| {
                let members: Vec<usize> = analysed[range].to_vec();
                let a: Vec<Analysis> = members.iter().map(|&i| self.analyses[&self.records[i].id]).collect();
                Group { verdicts: lumen_cull::rank(&a), members }
            })
            .collect();
        self.verdicts = self
            .groups
            .iter()
            .flat_map(|g| g.members.iter().zip(&g.verdicts).map(|(&i, v)| (self.records[i].id, (v.clone(), g.members.len()))))
            .collect();
        self.best_ids = self
            .groups
            .iter()
            // Only the frames that got the BEST badge: the best of each real burst (single shots excluded).
            .filter(|g| g.members.len() > 1)
            .flat_map(|g| g.members.iter().zip(&g.verdicts).filter(|(_, v)| v.best).map(|(&i, _)| self.records[i].id))
            .collect();
        if self.best_only {
            let pos = self.selected_pos().unwrap_or(0);
            self.rebuild_visible(pos);
        }
    }

    /// Best shot of the selected photo's burst becomes a Pick, the rest Rejected.
    pub(super) fn apply_suggestion(&mut self) {
        let Some(sel) = self.selected else { return };
        let Some(g) = self.groups.iter().find(|g| g.members.iter().any(|&i| self.records[i].id == sel)) else { return };
        if g.members.len() < 2 {
            return;
        }
        let changes: Vec<(usize, Flag)> = g
            .members
            .iter()
            .zip(&g.verdicts)
            .map(|(&i, v)| (i, if v.best { Flag::Pick } else { Flag::Rejected }))
            .collect();
        let best_id = changes.iter().find(|(_, f)| *f == Flag::Pick).map(|(i, _)| self.records[*i].id);
        let burst_name = self.records[g.members[0]].file_name.clone();
        let mut undo = Vec::new();
        for (i, f) in changes {
            let before = self.marks_at(i);
            if let Err(e) = self.catalog.set_flag(self.records[i].id, f) {
                self.status = format!("Could not save: {e}");
                break;
            }
            self.records[i].flag = f;
            undo.push(super::history::Change { id: self.records[i].id, before, after: self.marks_at(i) });
        }
        // The whole burst undoes as one step.
        self.history.push(format!("Accept suggestion for burst at {burst_name}"), undo);
        self.selected = best_id;
        let pos = self.selected_pos().unwrap_or(0);
        self.rebuild_visible(pos);
        self.scroll_to_selected = true;
    }

    pub(super) fn cull_view(&mut self, ui: &mut egui::Ui) {
        // Header: progress and options.
        ui.horizontal(|ui| {
            if let Some(job) = &self.analyzer {
                ui.spinner();
                ui.label(format!("Analysing sharpness, faces, eyes and subjects… {}/{}", job.done, job.total));
            } else {
                let bursts = self.groups.iter().filter(|g| g.members.len() > 1).count();
                let singles = self.groups.len() - bursts;
                ui.label(format!("{bursts} bursts · {singles} single shots"));
            }
            // A single shot is the best of its own group, so Best only always includes them.
            if self.best_only {
                let mut on = true;
                ui.add_enabled(false, egui::Checkbox::new(&mut on, "Show single shots"))
                    .on_disabled_hover_text("Best only already includes single shots");
            } else {
                ui.checkbox(&mut self.show_singles, "Show single shots");
            }
            ui.label(RichText::new("A = accept suggestion for this burst (best → Pick, rest → Rejected)").weak().small());
        });
        ui.separator();

        let pad = 5.0;
        let side = 170.0;
        let cell = vec2(side + 2.0 * pad, side + 2.0 * pad + 18.0);
        let text_h = 32.0;
        let mut clicked = None;
        let mut double_clicked = None;
        let mut apply_for = None;
        let mut wanted = Vec::new();
        let scroll_to = std::mem::take(&mut self.scroll_to_selected);

        egui::ScrollArea::vertical().id_salt("cull").auto_shrink([false, false]).show(ui, |ui| {
            for (gi, g) in self.groups.iter().enumerate() {
                if g.members.len() < 2 && !self.show_singles && !self.best_only {
                    continue;
                }
                let shown: Vec<(usize, &Verdict)> = g
                    .members
                    .iter()
                    .zip(&g.verdicts)
                    .filter(|(i, _)| self.pos_of.contains_key(&self.records[**i].id))
                    .map(|(i, v)| (*i, v))
                    .collect();
                if shown.is_empty() {
                    continue;
                }
                ui.horizontal(|ui| {
                    let first = &self.records[g.members[0]].file_name;
                    let last = &self.records[*g.members.last().unwrap()].file_name;
                    let title = if g.members.len() > 1 {
                        format!("Burst of {} · {first} – {last}", g.members.len())
                    } else {
                        format!("Single shot · {first}")
                    };
                    ui.label(RichText::new(title).strong());
                    if g.members.len() > 1 && ui.small_button("Accept suggestion").clicked() {
                        apply_for = Some(gi);
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    for (i, v) in &shown {
                        let r = &self.records[*i];
                        let (block, _) = ui.allocate_exact_size(vec2(cell.x, cell.y + text_h), Sense::hover());
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(block));
                        let resp = self.cell(&mut child, *i, cell, pad);
                        if !ui.is_rect_visible(block) {
                            continue;
                        }
                        if !self.thumbs.contains_key(&r.id) && !self.failed.contains_key(&r.id) {
                            wanted.push((r.id, super::source(r)));
                        }
                        if scroll_to && self.selected == Some(r.id) {
                            ui.scroll_to_rect(block, Some(egui::Align::Center));
                        }
                        let p = ui.painter_at(block);
                        let text_rect = Rect::from_min_size(pos2(block.min.x + 2.0, block.min.y + cell.y + 2.0), vec2(cell.x - 4.0, text_h - 4.0));
                        if v.best && g.members.len() > 1 {
                            let badge = Rect::from_min_size(block.min + vec2(pad + 4.0, pad + 4.0), vec2(42.0, 18.0));
                            p.rect_filled(badge, 3.0, Color32::from_rgb(40, 160, 80));
                            p.text(badge.center(), Align2::CENTER_CENTER, "BEST", FontId::proportional(12.0), Color32::WHITE);
                        }
                        // Closed eyes are the most common reason to throw a people shot away:
                        // mark them on the photo itself so they stand out while scanning.
                        if self.analyses.get(&r.id).is_some_and(|a| a.eyes_closed > 0) {
                            let badge = Rect::from_min_size(pos2(block.min.x + cell.x - pad - 4.0 - 92.0, block.min.y + pad + 4.0), vec2(92.0, 18.0));
                            p.rect_filled(badge, 3.0, Color32::from_rgb(200, 50, 50));
                            p.text(badge.center(), Align2::CENTER_CENTER, "EYES CLOSED", FontId::proportional(11.5), Color32::WHITE);
                        }
                        let (text, color) = if v.reasons.is_empty() {
                            (String::new(), Color32::GRAY)
                        } else if v.best {
                            (v.reasons.join(" · "), Color32::from_rgb(120, 210, 140))
                        } else {
                            (v.reasons.join(" · "), Color32::from_rgb(235, 170, 80))
                        };
                        let galley = ui.painter().layout(text, FontId::proportional(11.5), color, text_rect.width());
                        p.galley(text_rect.min, galley, color);
                        if resp.clicked() {
                            clicked = Some(r.id);
                        }
                        if resp.double_clicked() {
                            double_clicked = Some(r.id);
                        }
                    }
                });
                ui.add_space(10.0);
            }
            if self.groups.is_empty() && self.analyzer.is_none() {
                ui.label("Nothing analysed yet.");
            }
        });

        self.loader.want_thumbs(wanted);
        if let Some(id) = clicked {
            self.selected = Some(id);
        }
        if let Some(id) = double_clicked {
            self.selected = Some(id);
            self.return_view = View::Cull;
            self.view = View::Loupe;
        }
        if let Some(gi) = apply_for {
            self.selected = Some(self.records[self.groups[gi].members[0]].id);
            self.apply_suggestion();
        }
    }
}
