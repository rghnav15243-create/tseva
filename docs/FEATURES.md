# TSEVA — the complete guide to what it does

**TSEVA** (צבע, Hebrew for *colour*; Tone · Saturation · Exposure · Vision · Adjustment) is a free photo editor and organiser for Windows, made as a fast, lightweight alternative to Adobe Lightroom Classic. It adds two things Lightroom doesn't have: **assisted culling** (it picks the best photo of every burst for you) and a full **Magnets studio** for designing and printing photo fridge magnets, including live at events.

- Version 1.2.0, free and open source (GPL-3.0-or-later).
- Windows 10/11, 64-bit. Installs per user, without admin rights.
- Everything runs on your own PC. No account, no cloud, no subscription. Photos, faces and AI results never leave the computer.
- Written in Rust. Uses your graphics card (NVIDIA, AMD or Intel) for drawing and for the heaviest image work.

The app has four tabs along the top: **Import · View · Edit · Magnets**.

---

## 1. Importing and organising

### Import
- Finds memory cards automatically (any drive with a DCIM folder), or choose any folder. Subfolders included.
- Tick or untick photos. Badges show photos already in the catalog and the **BEST** frame of each burst.
- **Add** photos where they are, **Copy** or **Move** them into a destination folder: the folder itself, folders by date (2026/2026-12-15) or a new named folder.
- Optional renaming to date and number (2026-12-15_0001.CR3), skipping photos already imported, applying a preset on import, and choosing the best photos right after importing.

### Catalogs
- Your library lives in a catalog file (.tsevacat). Make several (one per client or year), switch between your last 8.
- **Backups you can trust:** daily, weekly or on every close, to a folder you choose. Each backup is opened and checked before it counts; a banner warns if the last one failed or is overdue. Restore a whole catalog (the current one is kept aside), or just one photo's marks and edits, with a before/after table and undo.
- **Catalog checks:** the catalog is checked every time TSEVA starts. A damaged one is never opened as if fine; you're offered the newest good backup, a repair copy, or read-only. Catalog > Check Catalog runs a full check.
- **Crash safety:** if TSEVA didn't close properly, it says so next time and offers a check; a crash report stays on your PC (nothing is sent). Edits save themselves a moment after you stop changing them.
- **Safe imports:** copied and moved files are read back and compared before anything is deleted, and nothing is ever overwritten. An interrupted import can be resumed or rolled back.
- **Relocate Folders:** photos moved to a new drive are found again in one step, with a preview first.
- **Import Lightroom Catalog:** reads a Lightroom Classic .lrcat (without changing it) and brings over folders, ratings, flags, colour labels, keywords, captions, collections, stacks, virtual copies and edits. A report lists anything that couldn't come across, such as masks and smart collections.
- Appearance: Dark, Light or Match Windows.

### Folders, collections and stacks
- **Folders panel (F7):** folder tree with counts, favourites on top, colour labels, and tools to find or relink folders that moved.
- **Collections:** normal collections, **Smart Collections** that fill themselves from a filter, a **Quick Collection** (B) and a target collection.
- **Stacks:** group photos by hand (Ctrl+G), or automatically by capture time (within 1–60 s) and/or by similarity.
- **Virtual copies** (Ctrl+'): several versions of one photo, each with its own edits.

### Metadata and keywords
- Metadata panel (I): capture time, camera, lens, exposure, size, title, caption, keywords and IPTC fields (headline, creator, copyright, location).
- Keywords with counts; click one to filter. **Keyword sets** put 9 keywords on Alt+1–9 for fast tagging.
- **Edit Capture Time:** shift a whole shoot (for a camera clock that was wrong) or set an exact time.
- **XMP sidecars:** ratings, labels, keywords, titles and IPTC are written to and read from .xmp files that other programs understand.

### Finding photos
- **Filter bar (\\):** text search, flags, stars, colour labels, edited/unedited, camera, lens, keyword, ISO range, focal-length range. Save filters as presets or turn them into Smart Collections.
- **Visual Search (Ctrl+F):** type what's in the photo ("dog on the beach", "bride dancing") and TSEVA finds it, using an AI model on your PC. Right-click → **Find Similar Photos**.
- **Find Duplicates:** exact copies and near-duplicates (Loose/Normal/Strict). Choose per photo: keep, reject, remove from the catalog or move to the Recycle Bin. Nothing happens until you press Apply.
- **People (O):** finds faces and groups them by person. Name a person once and their name becomes a keyword on all their photos. Suggestions can be confirmed or rejected, and rejections are remembered.

---

## 2. Viewing and rating

- **Grid (G):** resizable thumbnails (Ctrl+wheel). Overlays show stars, flags, colour labels, "Best of N", "Eyes closed", stacks and videos.
- **Single photo (E / Enter / double-click):** zoom to 800% around the cursor, pan, filmstrip, info card.
- **Focus point (Shift+F):** shows where the camera focused, for Sony, Canon, Nikon Z, Fujifilm, OM/Olympus and Panasonic/Leica.
- **Compare (Shift+C):** the Select (your keeper) next to a Candidate; Left / Right step the Candidate through the selection or the folder, S swaps, Up makes the Candidate the Select. Zoom and pan are locked together (L turns the lock off). Each photo shows its name, marks, why culling rated it so (Best of N, eyes closed) and a sharpness bar that is comparable between the two.
- **Survey (N):** all selected photos tiled to fit (2 to 12 and more). Click to focus one, then rate or flag it; Delete or the cross takes it out of the survey without changing its flag. Z or Ctrl+wheel zooms every tile to the same point, to check focus across a burst. The sharpest photo and those with closed eyes are marked.
- **Faces (F) in Compare and Survey:** close-ups of each photo's faces, upright and side by side, to compare expressions and closed eyes. Found in the background and kept while the view is open.
- **Rating:** stars 0–5, Pick / Reject / Unflag (P / X / U), colour labels (6–9). Shift plus the key rates and moves to the next photo; or tick Auto-advance.
- **Undo / Redo** (Ctrl+Z / Ctrl+Y) for ratings, keywords, collections, capture times and more, up to 500 steps.
- **Videos** (MP4, MOV, MTS, MKV, AVI and more): play them with hardware decoding, step frames, rate, label, keyword and collect them. Videos can't be edited.

---

## 3. Choose Best Photos (assisted culling)

Press **C** (or the header button) and TSEVA goes through the photos:

1. **Groups bursts:** frames taken within 4 seconds of each other that show the same scene.
2. **Judges every frame** with AI models that run on your PC:
   - counts the faces, and checks each important face for **closed eyes** and **smiles**;
   - finds the subject (person, bird, animal, vehicle) and measures how **sharp the subject** is, not just the whole frame;
   - checks for **blown highlights** and **crushed shadows**.
3. **Picks the best frame** of each burst. Closed eyes count most, then sharpness, exposure and smiles.
4. Switches to **Best Only** (Shift+B): the best of each burst plus all single shots.

Every photo gets a plain reason ("Sharpest, eyes open, everyone smiling", "Eyes closed (1 of 2)", "Subject softer than best (62%)"). Press **A** to accept: the best becomes a Pick and the rest Rejected, all in one undoable step. Culling never runs by itself, only when you press the button. It can also run during import. A 2,000-photo event takes about a minute and a half on a modern PC.

---

## 4. Edit (D)

Edit opens the actual RAW file, not the camera's JPEG preview, and renders it live as you drag sliders. The panel has five tabs: **Edit · Crop · Remove · Masks · History**.

### Top of the panel
- **Histogram** with the colour under the cursor; click it for a **vectorscope**.
- **Auto** (balances exposure and tone), **B&W** (V), **Previous** (settings from the last photo you edited), **Reset**.
- **Profile:** Camera (matches your camera's own colours), Standard, Vivid, Flat.
- **Presets:** hover any preset to preview it on the photo before choosing.

### Adjustments
- **White Balance:** As Shot, Daylight, Cloudy, Shade, Tungsten, Fluorescent, Flash, Auto; eyedropper (W); Temperature in Kelvin and Tint.
- **Tone:** Exposure, Contrast, Highlights, Shadows, Whites, Blacks.
- **Presence:** Texture, Clarity, Dehaze, Vibrance, Saturation.
- **Tone Curve:** parametric (Highlights, Lights, Darks, Shadows), point curve, and separate Red/Green/Blue curves.
- **Color Mixer:** Hue, Saturation and Luminance for 8 colours, plus **Point Color** (pick an exact colour with an eyedropper and shift just that).
- **Color Grading:** Shadows, Midtones, Highlights and Global wheels with Blending and Balance. Also works on black-and-white photos for toning (sepia, split tone).
- **B&W Mix:** how bright each colour becomes in black and white.
- **Detail:** Sharpening (Amount, Radius, Detail, Masking) and Noise Reduction (Luminance, Color, with Auto from ISO).
- **AI Denoise:** removes heavy high-ISO noise while keeping detail, using an AI model on your graphics card. Mix it in with an Amount slider.
- **Effects:** post-crop vignette and film grain (Amount, Size, Roughness).
- **Calibration:** shadow tint and the red/green/blue primaries.
- **Lens Corrections:** automatic correction from the lens profile stored in Sony files (distortion, vignetting, colour fringes), manual distortion and vignetting, and **Defringe** with an eyedropper. Save corrections as the default for a lens.

### Crop (R)
- 18 aspect ratios (1×1, 4×5, 2×3, 16×9, A4, XPan, cinema ratios…) or your own.
- Straighten by angle, by drawing along the horizon, or **Auto**. Rotate, flip.
- **Transform / Upright:** Auto, Level, Vertical, Full, plus Vertical/Horizontal perspective, Aspect, Scale and Offset sliders.

### Remove (Q)
- **Remove, Heal, Clone** brushes with a movable source, and **Red Eye**.
- **Generative Remove (Alt+G):** paint over a person, object, reflection or wire and AI fills in the background (about 10 seconds).
- **Find distractions:** detects small people in the background (Alt+P) and sensor dust spots (Alt+S); accept them one by one or all at once.

### Masks (Shift+W): local adjustments
- **AI masks, one click:** Subject, People (one mask per person if you want), Sky, Background, Animals, any **Object** (drag a box or click it), and by **Depth**.
- **Landscape masks:** Sky, Water, Vegetation, Mountains, Natural Ground, Artificial Ground, Architecture.
- **Drawn masks:** Brush (with Auto Mask edge detection), Linear gradient, Radial gradient, Lasso.
- **Range masks:** by Color (up to 5 samples) or Brightness.
- Combine parts with Add / Subtract / Intersect, invert, duplicate, save and reuse masks.
- Each mask has Exposure, Contrast, Highlights, Shadows, Whites, Blacks, Temperature, Tint, Saturation, Hue, tint colour, Texture, Clarity, Dehaze and an overall Amount (0–200%).
- Built-in mask presets: Burn, Dodge, Iris Enhance, Soften Skin, Teeth Whitening.

### Lens Blur
Adds realistic background blur after the fact, using an AI depth map of the photo. Choose the bokeh shape (Circle, Bubble, 5-Blade, Ring), boost highlights into bokeh balls, pick what stays in focus (Auto, click the subject, or drag a range), and refine with a focus/blur brush.

### HDR and Soft Proofing
- **HDR:** keeps highlights brighter than white (1–4 stops of headroom), with an SDR version for normal screens and a visualisation mode.
- **Monitor colour management:** TSEVA uses the colour profile Windows has for your monitor, so wide-gamut and calibrated screens show colours correctly (Appearance menu; nothing changes on a standard sRGB screen). Exports are never affected.
- **Soft Proofing (S):** see how a photo will look in sRGB, Display P3, Adobe RGB or any printer profile on your PC, with out-of-gamut warnings and paper/ink simulation.

### Comparing and working faster
- Before/After (\\), split views (Y, Alt+Y), clipping warnings (J), **Reference view** (Shift+R: another photo beside this one to match the look).
- **History:** every change is a named step; hover to preview, click to go back. **Snapshots** save a version to return to.
- **Copy / Paste Settings** (Ctrl+Shift+C / V) with a choice of 24 groups, and **Sync Settings** to every selected photo.
- **Match look** (in Sync Settings): copies an edit to a whole set and adapts Exposure and White Balance to each photo, from the camera's own exposure and white balance, so frames shot a little faster or under shifting auto white balance come out the same. Photos taken in other light are matched by how they look instead. Ctrl+Z undoes it.
- **Rotate** (Ctrl+[ / Ctrl+]) works in the grid too, on every selected photo.
- Zoom smoothly to 800% with full RAW detail.

### Presets: 43 built in, plus your own
- **Color:** Punchy, Soft & Bright, Matte, Warm Film, Cool Fade, Landscape, Portrait.
- **Film Simulations** (in the spirit of Fujifilm's film simulations): Reportage, Street Negative, Vivid Slide, Standard Slide, Soft Slide, Studio Negative, Studio Negative Hi, Cinema, Bleach Bypass, Golden Negative, True Negative, Fine Grain Mono, Fine Grain Mono Red, Sepia.
- **Film Stocks** (in the spirit of classic films): Portrait 160 / 400 / 800 (Portra-style), Vivid 100 (Ektar), Gold 200, Everyday 400 (UltraMax), Slide 100 (Ektachrome), Classic Slide 64 (Kodachrome), Tungsten 800 (CineStill 800T), Pastel 400 (Pro 400H), Everyday Green 400 (Superia), Classic Mono 400 (Tri-X), Smooth Mono 100 (T-Max), Street Mono 400 (HP5).
- **B&W:** High Contrast, Soft, Infrared Look. **Effects:** Vignette, Film Grain. **Detail:** Sharpen Landscape, Sharpen Portrait, High ISO.
- Save your own presets, update them, export and import them, and **import Lightroom presets** (.xmp and .lrtemplate).
- **LUTs:** import `.cube` LUTs, preview them by hovering, and set their strength. **Export as LUT for Video** turns a photo's colour and tone into a `.cube` for DaVinci Resolve, Premiere, Final Cut and CapCut, so video matches your photos. **ISO-adaptive presets** blend between settings saved at different ISOs.

The film looks are TSEVA's own approximations; TSEVA isn't affiliated with Fujifilm, Kodak or Ilford.

---

## 5. Photo Merge

- **HDR (Ctrl+H):** merges 2–9 bracketed exposures, with automatic alignment and ghost removal (for moving people or leaves).
- **Panorama (Ctrl+M):** spherical, cylindrical or perspective, with Boundary Warp, Fill Edges and Auto Crop.
- **HDR Panorama:** both at once.
- **Flat-Field Correction:** removes lens vignetting and colour shading using a photo of a white card.
- Results are saved as editable DNG files next to the originals.

---

## 6. Export

- **Formats:** JPEG (with a file-size limit), TIFF (8/16-bit, compressed), PNG, **AVIF**, **JPEG XL**, DNG, or the original file.
- **HDR export:** HDR PQ, HLG, and Ultra HDR JPEG.
- **Colour spaces:** sRGB, Display P3, Adobe RGB, ProPhoto RGB, with the profile embedded.
- **Sizing:** full size, long or short edge, width and height, megapixels or percentage; "don't enlarge"; resolution.
- **Naming:** original name, date, sequence numbers, custom text, or your own template.
- **Output sharpening** for screen, matte or glossy paper.
- **Metadata:** copyright only or everything, your copyright line, remove GPS location.
- **Text watermark** with size, opacity and position.
- Export presets, **Export with Previous** (Ctrl+Alt+Shift+E), and exports of several photos at once.

---

## 7. Magnets: design and print photo magnets

A complete studio for photo fridge magnets: from photo to framed, cropped, quality-checked and printed sheets.

### Projects
- Each job is a project (an event or an order). Start from scratch or from a template.
- **Magnet sizes:** 7.4 × 10.5 cm (8 per A4, the default), 5×5, 5×7, 6.5×9, 7×7, 8×8 cm or custom; portrait or landscape; resolution, bleed, safe area, rounded corners; rectangle, circle/ellipse or a custom cut shape.
- Add photos from your library (with their edits), from files, or by dragging them into the window.

### Magnets grid
- Every magnet shows its frame and status (Needs editing / Ready / Approved). Filter by status, warnings or missing frames.
- Set copies per magnet, captions, and copy one magnet's frame and settings to others.
- **Automatic quality check** before printing: too few pixels for the size, blurry, blown highlights, too dark, a face cut off or too near the edge, duplicates, missing frame. Fix buttons for the common problems.

### Crop
- Drag and zoom the photo inside its frame, rotate, flip, fill or fit.
- **Auto (faces):** centres the crop on the faces, keeping them inside the safe area.
- Shows the bleed and safe area, and **Mark Ready and Next** (Space) for speed.
- **Collages:** frames with several photo areas; drag photos from a strip straight into each area.

### Frame maker
- Design your own frames with layers: text, lines, shapes (stars, hearts, Star of David, polygons), borders (single, double, dashed, glitter), sparkles, shadows, photo areas and images.
- **Text:** event name, date and guest name placeholders; outline, shadow, glow, letter spacing and **text on an arc**. Hebrew fonts bundled (Secular One, Suez One, Karantina, Varela Round, Rubik, Amatic SC) plus all Windows fonts, with correct right-to-left text.
- **Elements:** balloons, confetti, ribbon, gift, candle, music note, crown, tefillin box, scroll, hearts and more; import your own PNG, JPG or SVG (with white-background removal).
- **Templates:** Bar Mitzvah, Bat Mitzvah, Wedding, Birthday, Brit/baby and Elegant, each in portrait and landscape, plus 3-photo strip and 4-photo collage.
- **Import a finished frame picture:** its white middle becomes the photo area.
- Align, distribute, group, lock, snap to edges and the safe area, nudge by 0.1 mm.
- A different frame can be used automatically for landscape photos.

### Print
- Picks your photo printer automatically (Epson EcoTank such as the L8050, Canon SELPHY, DNP, Mitsubishi).
- Paper: A3, A4, A5, A6, Letter, 10×15, 13×18, 15×20, custom, or roll.
- **Layouts:** as many as fit, rows × columns, one per page, or **Puzzle** (one photo cut into pieces). One-click **8 per A4 borderless**.
- Cut lines, crop marks, registration marks for die cutters, numbers and file names.
- **Printer calibration:** print a test sheet, measure two lines and TSEVA corrects the offset and scale so magnets line up with your cutter.
- **Print backs** (a design on the back), including a guided flip for printers without double-sided printing.
- Printer colour profiles and soft-proofing of the page, plus a .cube colour look (LUT) for a whole project.
- **Export sheets** as PDF, JPEG, PNG or TIFF, or single magnets.
- Print history with one-click reprints, and a check before printing that warns about problems.

### Event mode: printing live at an event
- **Setup:** event name and date, frame, magnet size, cutter, printer, paper, a **hot folder** the camera or phone saves into, an optional look applied to every photo, and a price per magnet.
- **Live:** every new photo instantly becomes a framed, face-centred magnet with a guest number. One key (Space) queues it, and full sheets print automatically.
- **Fast keys** (you can change them): queue, skip, print now, newest photo, auto exposure, rotate, copies 1–9.
- **Smart extras:** picks the best frame of a burst, copies = number of faces, keeps an order together on one sheet, fills empty slots with a house card (your logo or a QR code) or spare copies, and enlarges small photos with a sharper filter.
- **Several printers at once:** by magnet size, taking turns or least busy, with automatic failover if one jams.
- **More sources:** extra folders, memory cards, and **guest uploads over Wi-Fi** (guests scan a QR code and send photos from their phones; off until you switch it on).
- **Guest screen** on a second monitor: latest magnets, pickup numbers, the upload QR code, and optional guest approval by touch.
- **Operator tools:** big touch buttons, dark booth mode, low power mode, PIN lock.
- **Tracking:** reprints, spoiled sheets with reasons, collected magnets, costs (paper, blanks, ink), revenue and profit.
- **Report at the end:** totals and a per-hour chart, saved as text, CSV or PDF, plus a **client gallery** of every framed magnet sorted by guest number.
- Everything saves on every change, so a crash loses nothing.

---

## 8. Cameras and file types

- **RAW:** Sony (ARW, SRF, SR2), Canon (CR3, CR2, CRW), Nikon (NEF, NRW), Fujifilm (RAF), OM System / Olympus (ORF), Panasonic (RW2), Pentax (PEF), Samsung (SRW), Leica (RWL), Hasselblad (3FR, FFF), Phase One (IIQ), GoPro (GPR), DNG and more. TSEVA's RAW engine (LibRaw) knows about 1,180 camera models. It's tested most on the Sony A7 IV, A7 III and Canon R10.
- **Other photos:** JPEG, PNG, TIFF, HEIC/HEIF (HEIC needs Microsoft's free HEIF extension).
- **RAW+JPEG pairs** show once, as the RAW.
- **Videos:** MP4, MOV, M4V, AVI, MTS, M2TS, MKV, 3GP, WMV (HEVC needs Microsoft's HEVC extension).

---

## 9. Speed and hardware

- Built for speed: about 2,000 thumbnails a second, slider changes in 5–25 ms, almost no CPU use while idle, so it's light on a laptop battery.
- **Graphics cards:** picks the best GPU and driver path for NVIDIA, AMD and Intel, and the dedicated GPU on gaming laptops. Uses it for drawing, blur and noise-reduction steps, and the AI: Generative Remove (about 0.8 s instead of 15 s on the CPU), landscape masks, objects on click and depth run on the graphics card, with an automatic fallback to the CPU.
- **CPU:** uses every core and AVX2 instructions where available, with a fallback for older CPUs.
- AI results (masks, depth, fills, denoise, face and search data) are saved, so they're computed only once per photo.

### The AI models (all run on your PC, all free for commercial use)
Face detection (YuNet), face recognition (SFace), expressions (MobileFaceNet), eyes (Intel open/closed eye, MediaPipe Face Mesh), objects (NanoDet), people (PP-HumanSeg), subject (U-2-Net), objects on click (MobileSAM), landscape (DETR), depth (Depth Anything V2), Generative Remove (LaMa), AI Denoise (NAFNet), visual search (CLIP).

---

## 10. Installing

- **Check for Updates** (About TSEVA): only when you click, asks GitHub for the latest release, downloads the installer, verifies its SHA-256 against GitHub, and installs it. Catalogs, edits, presets and LUTs are kept.
- One installer file, **TSEVA-Setup-1.2.0.exe** (about 1.3 GB, mostly the AI models). It installs for the current user without admin rights, adds Start menu and optional desktop shortcuts, and appears in Windows "Installed apps" for uninstalling.
- Uninstalling keeps your catalogs and settings.
- A **Buy me a coffee** link in the app supports the project.

---

## 11. Not included yet

- A sort-order control in the grid.
- Focus stacking; tethered shooting; map/geotagging; slideshow, book and web modules; cloud sync.
- Writing edits into XMP files (edits live in the catalog).
- Per-mask sharpening, noise, curves and grain.
- AI on the graphics card has been tested on AMD; other cards fall back to the CPU if anything goes wrong.
- Windows only (no Mac or Linux version).
