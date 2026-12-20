# Getting Started

TSEVA is a photo editor and organiser for photographers: bring photos in, find the best ones, edit them, and export or print them. Everything runs on your own PC; nothing is uploaded.

## The four places

The switch at the top of the window takes you between them:

- **Import** brings photos in from a memory card or a folder.
- **View** is where you look through photos, rate them and choose the keepers.
- **Edit** is for adjusting one photo: light, colour, crop, retouching and more.
- **Magnets** designs and prints photo magnets.

## Your first ten minutes

- Press **Import** and pick your memory card or a folder. Choose whether to copy the photos to your computer or leave them where they are, then press **Import**.
- In **View**, press **Choose Best Photos**. TSEVA groups bursts and marks the best frame of each.
- Press **Best Only** to see just those, rate or flag them, and step through with the arrow keys.
- Press `D` to edit a photo. Every change is saved by itself, and your original file is never changed.
- Press `Ctrl+Shift+E` to export the finished photos as JPEGs.

## Your originals are safe

TSEVA never writes to your photo files. Ratings, edits and everything else live in the catalog, a small file of its own. Removing a photo from TSEVA only takes it out of the catalog; files go to the Recycle Bin only when you choose that.

# Importing

## From a memory card or folder

Open **Import**. On the left are the photos it found; tick the ones you want (all new photos are ticked at first). On the right:

- **Copy** puts the photos in a folder on your computer, sorted by date if you like. **Add** leaves them where they are.
- **Rename** to date and number, for example 2026-12-15_0001.CR3.
- **Skip duplicates** leaves out photos already in your catalog.
- **Apply a preset** gives every photo a starting look.
- **Choose Best Photos after importing** runs culling straight away.

Copied files are read back and checked before anything is removed, and nothing is ever overwritten. If an import is interrupted, TSEVA offers to resume or undo it next time.

## Adding a folder you already have

Press **Add a Folder…** (`Ctrl+O`) to show photos where they are without copying them.

## Importing from Lightroom

Catalog menu, **Import Lightroom Catalog…**: pick the .lrcat file. TSEVA reads it without changing it and brings over folders, ratings, flags, colour labels, keywords, captions, collections, stacks, virtual copies and edits. If the photos have moved, press **Find…** next to a folder to show TSEVA where they are now. A report at the end lists anything that couldn't come across, such as masks and smart collections.

# Viewing and Choosing

## Grid and single photo

- `G` shows the grid, `E` or `Enter` one photo large. `Space` switches between them.
- Arrow keys move between photos. `Ctrl` + wheel changes the thumbnail size.
- `Z` zooms to 100% and back; `Ctrl` + wheel zooms smoothly, drag to look around. Zoomed in, you see the RAW file's full detail with your edits.

## Rating, flags and labels

- `1` to `5` give stars, `0` clears them. `[` and `]` lower or raise the rating.
- `P` picks a photo, `X` rejects it, `U` clears the flag.
- `6` red, `7` yellow, `8` green, `9` blue colour labels.
- Hold `Shift` with any of these to mark the photo and move to the next one.
- Every key also has a button in the bar at the bottom.

## Choose Best Photos

Press **Choose Best Photos** (`C`). TSEVA groups photos taken moments apart and picks the best of each group by sharpness, open eyes, smiles and exposure. The chosen photo gets a green **Best of N** badge, and photos with closed eyes get a red badge.

- **Best Only** (`Shift+B`) shows only the chosen photos.
- Nothing is deleted or flagged for you; it's a suggestion. Press `A` to accept a suggestion as a pick.

## Compare and Survey

- **Compare** (`Shift+C`): your Select next to a Candidate, zoomed together. Left and Right try the next Candidate, `S` swaps them, Up makes the Candidate your Select.
- **Survey** (`N`): every selected photo side by side. Click one to rate or flag it; `Delete` takes it out of the survey (it stays in your catalog).
- In both, `F` shows close-ups of everyone's faces so you can compare expressions and closed eyes. `L` unlocks the zoom.

## Finding photos

- **Filter** in the top bar: by flag, rating, or your saved filters. `\` opens the filter bar for text, labels, camera and lens.
- **People** (`O`): TSEVA groups the same face across photos. Give a person a name to find all their photos.
- **Visual Search** (`Ctrl+F`): describe what you're looking for ("bride and groom dancing", "cake") and TSEVA finds it.

## Organising

- **Folders panel** (`F7`), **collections**, and **Quick Collection** (`B`).
- **Stacks**: `Ctrl+G` stacks the selected photos, `S` opens and closes a stack.
- **Keywords** (`Ctrl+K`), title, caption and copyright in the info panel (`I`).
- `Ctrl+A` selects all, `Ctrl+D` selects none, `Ctrl` or `Shift` + click to select several.

# Editing

Press `D` or **Edit**. The panel on the right holds every tool; sections fold away so the panel stays short.

## The basics

- **Auto** sets a good starting point. **Previous** copies the last photo's edit.
- **White Balance**: Temperature and Tint, or press `W` and click something that should be neutral grey.
- **Tone**: Exposure, Contrast, Highlights, Shadows, Whites, Blacks.
- **Presence**: Texture, Clarity, Dehaze, Vibrance, Saturation.
- Double-click a slider to reset it. `\` shows the photo before and after, `Y` a split view, `J` warns about clipped highlights and shadows.

## Presets and profiles

**Presets** holds 43 looks, including Film Simulations and Film Stocks, plus your own. Hover a preset to preview it on the photo. To save your own, make an edit and choose **Save Current Settings as Preset…** at the bottom of the Presets list.

**Import…** in the Presets list brings in TSEVA presets, Lightroom presets (`.xmp`, and the older `.lrtemplate`) and LUTs (`.cube`). Settings TSEVA has no match for are skipped, and the status line says how many.

## LUTs

A LUT (`.cube` file) is a ready-made colour look, the kind sold in LUT packs and used in video editors. After importing, your LUTs are in **Presets, LUTs**: hover one to preview it, click to use it. A LUT row then appears under Presets, with an **Amount** slider (100 is the full look) and **Remove**. The LUT is applied after your other colour settings, before grain and vignette, and it is saved with the photo, synced with **LUT** in Sync Settings, and kept in presets that include it.

**Export as LUT for Video…** in the Presets list does the opposite: it saves the photo's colour and tone as a `.cube` you can load in DaVinci Resolve, Premiere Pro, Final Cut Pro, CapCut and other video apps, so your videos match your photos. The LUT is made for footage in Rec.709 (normal, non-log video). For log footage, first apply your camera's conversion to Rec.709, then this LUT. A LUT can only hold settings that act on each colour alone, so masks, Texture, Clarity, Dehaze, Highlights, Shadows, sharpening, noise reduction, vignette, grain, crop and retouching are left out.

## Crop and rotate

`R` opens Crop. Pick a ratio, drag the corners, and straighten by dragging the Angle slider or drawing along the horizon. `X` swaps portrait and landscape. `Ctrl+[` and `Ctrl+]` rotate, also in the grid for every selected photo.

## Remove and Generative Remove

`Q` opens Remove. Paint over a spot, a wire or a person; TSEVA fills it in. **Generative** rebuilds larger areas with AI.

## Masks

`Shift+W` opens Masks for local changes: Subject, Sky, People (with faces, skin, hair, clothes), Objects (click one), Landscape (water, plants, mountains…), Depth, brush, linear and radial gradients, and colour or brightness ranges. Each mask has its own sliders.

## Lens Blur and AI Denoise

- **Lens Blur** adds background blur that follows the photo's depth. Paint where it should stay sharp.
- **AI Denoise** in Detail cleans up high-ISO photos while keeping detail.

## History, snapshots and syncing

- **History** lists every change; hover to preview, click to go back. `Ctrl+N` saves a snapshot.
- `Ctrl+Shift+C` copies settings and `Ctrl+Shift+V` pastes them on other photos.
- **Sync** (`Ctrl+Shift+S`) copies the active photo's settings to every selected photo. Tick **Match look** to also adapt Exposure and White Balance to each photo, so a whole set looks the same even where the light changed.
- `Ctrl+Z` undoes, `Ctrl+Y` redoes, including syncs.

## Merging

Library menu, **Merge**: **HDR** (`Ctrl+H`) combines bracketed exposures, **Panorama** (`Ctrl+M`) stitches photos side by side.

# Exporting and Printing

## Export

`Ctrl+Shift+E` or **Export** in the top bar. Choose the format (JPEG, PNG, TIFF, DNG, AVIF, JPEG XL), size, sharpening, colour space, a watermark and where to save. **Export with Previous** repeats your last export in one step.

## Soft proofing

In Edit, **Soft Proofing** shows how a photo will look printed or in another colour space, with warnings where colours can't be reproduced.

# Magnets

The Magnets tab designs photo magnets and prints them, including live at an event. Magnets is an extension; if you don't see the tab, add it from **About TSEVA**, **Extensions…**.

## A project

- Each event is a project. Add photos with **Add Selected Photos** or **Add Files…**.
- Choose the magnet size (for example 7.5 × 10 cm, eight to an A4 sheet), frame, and copies.
- **Crop** places each photo in its frame; faces are kept in view automatically.
- Mark magnets **Ready** when they're done; the filters show what still needs work.

## Frames

**Frames** opens the frame maker: shapes, lines, text and elements, saved for reuse. Text such as the event name and date fills itself in.

## Printing

**Print** lays magnets out on sheets with cut marks and sends them to your printer. **Event** mode is for printing on the spot: new photos appear as they arrive, and you print with as few clicks as possible.

# Safety and Backups

## Backups

Catalog menu, **Back Up Now**, or set a schedule (daily, weekly, or every time TSEVA closes) in the backup settings. Each backup is checked after it's made. A banner under the top bar tells you if the last backup failed or is overdue.

## If something goes wrong

- TSEVA checks the catalog each time it starts. If it's damaged, you're offered the newest good backup, a repaired copy, or opening it read-only. The damaged file is kept.
- **Restore from Backup…** brings back a whole catalog. Right-click a photo for **Restore from Backup…** to bring back just that photo's marks and edits.
- If TSEVA closed unexpectedly, it says so next time and keeps a crash report on your PC. Nothing is sent anywhere.

## Moved your photos?

Catalog menu, **Relocate Folders…**: point TSEVA at the new place and it finds every photo again, with a preview before anything changes.

# Settings

## Appearance and colour

- Catalog menu, **Appearance**: Dark, Light, or Match Windows.
- **Colour management** uses your monitor's colour profile, so photos look right on wide-gamut and calibrated screens.

## Extensions

Magnets is an extension: tick it in the installer, or add or remove it any time from the catalog menu, **About TSEVA**, **Extensions…**. Removing it hides the Magnets tab and keeps your magnet projects, so adding it again brings them back.

## Updates

TSEVA never goes online by itself. To look for a new version, open the catalog menu, **About TSEVA**, **Check for Updates…**, and click **Check Now**. TSEVA asks GitHub for the latest release; nothing about you or your photos is sent. If there is a newer version, **Download and Install** downloads the installer, checks that it matches the release on GitHub, and **Install Now** closes TSEVA and starts it. Updating replaces only the program: your catalogs, edits, presets and LUTs stay as they are, and there's no need to uninstall the old version first.

## Catalogs

Keep one catalog or several (per client or per year). The catalog menu switches between your recent catalogs and makes new ones.

# Keyboard Shortcuts

## Moving around

| `G` / `Esc` | Grid |
| `E` / `Enter` | One photo large |
| `Space` | Switch grid and single photo |
| `D` | Edit |
| `Shift+C` | Compare |
| `N` | Survey |
| `Ctrl+Shift+I` | Import |
| Arrow keys | Next and previous photo |
| `Home` / `End` | First and last photo |
| `Z` | Zoom to 100% and back |
| `Ctrl+Plus` / `Ctrl+Minus` / `Ctrl+0` | Zoom in, out, fit |
| `F1` | This manual |

## Rating and choosing

| `1`–`5`, `0` | Stars, clear |
| `[` / `]` | Lower / raise rating |
| `P` / `X` / `U` | Pick / reject / clear flag |
| `6` `7` `8` `9` | Red, yellow, green, blue label |
| `Shift` + any of these | Mark and go to the next photo |
| `C` | Choose Best Photos |
| `Shift+B` | Best Only |
| `A` | Accept the suggestion |
| `B` | Quick Collection |
| `I` | Info panel |

## Editing

| `R` | Crop |
| `Q` | Remove |
| `Shift+W` | Masks |
| `V` | Black & white |
| `W` | White balance picker |
| `\` | Before / after |
| `Y` / `Alt+Y` | Split view |
| `J` | Clipping warnings |
| `Shift+R` | Reference photo beside this one |
| `Ctrl+N` | Snapshot |
| `Ctrl+[` / `Ctrl+]` | Rotate |

## Catalog and files

| `Ctrl+O` | Add a folder |
| `Ctrl+A` / `Ctrl+D` | Select all / none |
| `Ctrl+Shift+C` / `Ctrl+Shift+V` | Copy / paste settings |
| `Ctrl+Shift+S` | Sync settings |
| `Ctrl+Shift+E` | Export |
| `Ctrl+Alt+Shift+E` | Export with previous settings |
| `Ctrl+G` / `Ctrl+Shift+G` | Stack / unstack |
| `Ctrl+K` | Keywords |
| `Ctrl+F` | Visual Search |
| `O` | People |
| `F7` | Folders panel |
| `Ctrl+Z` / `Ctrl+Y` | Undo / redo |
