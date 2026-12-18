# Project plan: a fast, free RAW editor with assisted culling

Working name: **TSEVA** (can change later)

## Goals
- **Fast with big shoots.** A folder of 300–3,000 RAW files should open in seconds, and scrolling and culling should stay smooth. This is the main reason to build the app.
- **Assisted culling is the standout feature.** Group near-identical shots, check eyes open, smiles, sharpness and exposure, then pick the best frame in each group.
- **Lightroom-style editing.** Non-destructive edits, auto exposure, auto white balance, auto tone, masking, presets, and batch sync.
- **Free and offline.** All AI runs on your own machine. No cloud and no subscription.
- **Lightweight.** One native app with a small install and low memory use.

## Scope limits (they keep it fast and doable)
- **Cameras:** Sony A7 IV (ARW), Sony A7 III (ARW), Canon R10 (CR3). Also JPEG/HEIC/TIFF, because they're cheap to add.
- **Platform:** Windows first. The stack also runs on macOS and Linux later.
- **No** cloud sync, mobile app, print module, maps, or books.

## Rule: write our own core, reuse everything else
**We write the app itself**: the window and UI, catalog, background job system, cache, GPU pipeline, and the culling logic. That keeps it lean, with no heavy framework.
**Anything already solved and free, we reuse**: color science, demosaicing, lens data, AI models, codecs. We don't reinvent any of it.

**License decision:** The app will be **open source under GPL-3.0**. That lets us take algorithms and data directly from darktable and RawTherapee (both GPL). Since the app is free anyway, this costs nothing.

| What | Reused from | License | Notes |
|---|---|---|---|
| RAW decoding and camera color matrices | **LibRaw** | LGPL/CDDL | Covers ARW and CR3; matrices for all 3 cameras included |
| Camera color profiles (DCP) | **RawTherapee** profile collection | GPL | Better-than-matrix color for Sony/Canon bodies |
| Tone mapping and "look" | **darktable** filmic / sigmoid, RawTherapee tone curves | GPL | Ported to GPU shaders. Gives a good default look from day one |
| Adobe profiles | User's own Adobe DNG Converter install (optional) | Adobe's (free download, not redistributable) | The app can *read* them if they're installed, but we don't ship them |
| Demosaicing | LibRaw built-ins; RawTherapee **RCD / AMaZE** | LGPL / GPL | Ported to GPU later for speed |
| Auto white balance and auto levels | RawTherapee / darktable algorithms | GPL | Starting point for the Auto button |
| Lens correction | **lensfun** database | LGPL / CC-BY-SA | Profiles for common Sony and Canon lenses |
| Noise reduction | **Intel Open Image Denoise**; darktable denoise | Apache-2.0 / GPL | AI denoise without writing our own |
| Color management | **lcms2** | MIT | Display and export ICC |
| Metadata and XMP | **exiv2** or Rust `little_exif` | GPL / MIT | Ratings and keywords other apps can read |
| Face detection | **YuNet** (OpenCV zoo) | Apache/MIT | Small and fast |
| Eyes open and smiles | **MediaPipe Face Landmarker** blendshapes (`eyeBlink`, `mouthSmile`) | Apache-2.0 | One model covers both checks |
| Quality score | **CLIP + LAION aesthetic predictor** | MIT | Optional tie-breaker |
| Similar-shot grouping | CLIP embeddings / `image_hasher` crate | MIT | |
| AI masks (subject, person, sky) | **MediaPipe segmentation**, **SAM / MobileSAM** | Apache-2.0 | Click-to-mask and auto masks |
| Healing / object removal | **LaMa** big-lama inpainting (ONNX by Carve), MI-GAN as the small option | Apache-2.0 / MIT | Generative Remove |
| Depth map (Lens Blur, Depth Range) | **Depth Anything V2 Small** (ONNX by Hugging Face onnx-community; Base/Large are non-commercial, not used) | Apache-2.0 | |
| Landscape masks | **DETR ResNet-50 panoptic** (Facebook AI; ONNX by Xenova). SegFormer ADE20K was not used: NVIDIA's licence is non-commercial | Apache-2.0 | |
| HEIC and other formats | `image` crate, **libheif** | MIT / LGPL | |

Before any model ships, check its license. Some popular face models (for example InsightFace) are **non-commercial only**, so we avoid them.

## Tech stack
| Area | Choice | Why |
|---|---|---|
| Language | **Rust** | Native speed, memory safety, and no crashes from memory bugs |
| RAW decoding | **LibRaw** (through FFI) | Handles ARW and CR3 for all three cameras. Mature, LGPL |
| Image pipeline | **wgpu compute shaders** (GPU) | Edits render in real time. Works with DirectX 12 / Vulkan / Metal |
| UI | **egui** (immediate-mode, GPU-drawn) | Very light and fast with thousands of thumbnails. Could switch to Slint later if more polish is needed |
| Catalog | **SQLite** | One file, fast queries, handles 100k+ images |
| Edit storage | SQLite + optional **XMP sidecars** | Non-destructive. Ratings and flags stay compatible with other apps |
| AI inference | **ONNX Runtime** (`ort` crate) with DirectML/CUDA, CPU fallback | Runs local models on any GPU |
| Color | Linear ProPhoto/Rec.2020 working space, camera matrices from LibRaw, display ICC through lcms2 | Correct color |

## How it stays fast (the fix for Lightroom's problem)
1. **Culling uses the embedded JPEG previews.** Pulling them out takes milliseconds per file, so you can cull 300 files before any RAW is decoded. Tested: the A7 IV (7008×4672) and R10 (6000×4000) both embed a full-size JPEG, extracted in about 10–20 ms. The A7 III's still needs checking. Older Sony bodies may only have about 1616×1080, and there the zoomed-in checks fall back to a fast half-size RAW decode (about 0.3 s).
2. **Background work queue.** Thumbnails, full RAW decoding and AI scoring run on worker threads, ordered by what's on screen. The UI never waits for them.
3. **Tiered cache.** Thumbnails (256 px) and previews (2560 px) are kept on disk, and only full-resolution tiles are decoded when you zoom to 100%.
4. **GPU editing pipeline.** Moving a slider re-runs only the shader stages after the change, on a cached demosaiced image.
5. **Memory budget.** LRU caches have fixed limits, so memory doesn't keep growing until the app crashes.

## Assisted culling design
For each image:
- **Sharpness:** Laplacian variance over the whole frame and inside each face box, so subject sharpness counts more than the background.
- **Exposure:** Histogram clipping and how far mean brightness is from mid-grey.
- **Faces:** Detection with SCRFD or YuNet (small ONNX models).
- **Eyes open:** 5- or 68-point landmarks → eye aspect ratio. An eye-state classifier is the fallback.
- **Smile / expression:** A small expression classifier (FER-type ONNX model).
- **Overall quality (optional):** A NIMA- or CLIP-based aesthetic score.

Grouping:
- Split into **bursts** by capture time (for example under 2 s apart), then refine with **perceptual hash or CLIP embedding similarity**.

Choosing the best shot:
- Weighted score per frame. **Hard penalties** for closed eyes or a blurry subject. Ties are broken by expression, then sharpness, then quality.
- UI: groups appear as stacks, the best frame gets a badge, the rest are marked "reject?" with reasons ("eyes closed: person 2"). You make the final call with one key press.
- The weights can be adjusted. Later the app could learn from what you keep and reject.

## Editing features (in build order)
1. Basic: exposure, contrast, highlights/shadows, whites/blacks, white balance (temp/tint), vibrance/saturation
2. **Auto:** auto WB (gray-world plus a learned estimator), auto exposure/tone (histogram targets and scene key), "Auto" button and batch auto
3. Tone curve (parametric and point), HSL / color mixer, color grading
4. Detail: sharpening, noise reduction (start with a bilateral/NLM filter, AI denoise later), lens correction (lensfun)
5. Crop, straighten, rotate
6. **Masking:** brush, linear and radial gradients, then AI masks: **subject**, **sky**, **person/face** (segmentation ONNX models)
7. Healing/clone (spot removal)
8. Presets, copy/paste/sync settings, virtual copies, history and snapshots
9. Export: JPEG/TIFF/PNG, resize, sharpen for output, watermark, export presets

## Progress
- **Phase 0: done (2026-12-15).** LibRaw 0.21.3 builds in. A7 IV and R10 decode correctly. A7 III not tested yet.
- **Phase 1: built (2026-12-15).** 300 RAW files open in 0.71 s the first time and 0.07 s after that. That was measured on hard-linked copies of 2 files, so a real shoot will add disk reading time. Not done then: a filmstrip in the loupe, recursive folders, and JPEG/HEIC support (all done since). Added after testing: drag to pan, Ctrl+wheel zoom, and click for 100%.
- **Phase 2a: built (2026-12-15).** Bursts are grouped by time and look. Sharpness and exposure are scored, with a BEST badge and reasons, a Cull view, and one-key accept. Tested on a real 1,643-frame shoot: analysed in 3.9 s, 281 bursts. Lesson learned: whole-frame sharpness is reliable only between near-identical frames. In wide scenes with small distant subjects (cranes over fields), it measures scene texture, not focus. So grouping now uses a 12×8 brightness-map fingerprint with a strict threshold, and softness is only flagged at under 70%.
- **Phase 2b: built.** Subject-aware culling with local models run by tract (pure Rust, no extra DLL); `scripts/fetch-models.ps1` downloads and checksums them (~19 MB):
  - Faces: YuNet (MIT). Eyes and smiles: MediaPipe face mesh V2 + blendshapes (Apache-2.0), averaged with the OpenCV expression model for smiles. Subjects: NanoDet (Apache-2.0, 80 COCO classes incl. people, birds and animals), whole frame plus 2×2 tiles.
  - Sharpness is measured on the subject (faces, else the best person/animal boxes). Small subjects are measured on the full-size preview, at a fixed crop scale.
  - Only "key faces" are judged: at least half the size of the biggest face, not background-blurred, and not in profile.
  - Lessons: Intel's open/closed-eye model failed on camera photos (it was trained on infrared). Its README also has the output order backwards. YuNet's eye points are too rough to crop eyes from. The face mesh fixed both problems. "Looking down" still reads as closed; photographers may disagree on that one.
  - Tested on 728 R10 family photos (~2 min to analyse).
- **Culling UI and grouping (done):** culling runs only on the "Choose best photos" button and shows its results in the grid (Best only = best of each burst + singles; BEST/EYES CLOSED badges). Bursts: ≤ 4 s apart and composition difference ≤ 10 from both the previous *and* the first frame (stops slow pans chaining into one long burst). Family set: 30 → 78 bursts; wildlife: biggest burst 13, all one shot (checked on contact sheets).
- **Phase 3 started (Edit view, D):** `tseva-develop` decodes the RAW with LibRaw to linear sRGB (camera WB), then on the CPU: temperature/tint, exposure, one tone-curve LUT (whites, blacks, shadows, highlights, contrast, soft highlight shoulder), vibrance/saturation. 1.5 MP render ≈ 5 ms, RAW load ≈ 0.6 s, full-size JPEG export ≈ 6 s. Edits saved per photo in the catalog; one undo step per slider drag; edited grid thumbnails.
  - Default look calibrated against the cameras' own JPEGs (+1 EV baseline; Canon +0.5 more).
  - Auto WB: two estimates (bright near-neutral surfaces, and grey edges); only the correction both agree on, 80% of it, cooling capped at −25 and tint at ±15 so sunsets and lawns aren't "fixed".
  - Auto tone (LrC-like): each setting found by rendering a 480 px copy and measuring it (so local Highlights/Shadows are judged as seen): centre-weighted exposure (bright sky counts less; dark photos up to 0.44, bright ones only down to 0.58), highlights back under white (sensor-clipped areas ignored), shadows opened, contrast if flat, whites/blacks stretched (limited so bokeh isn't crushed). ~0.1–0.2 s. Keeps masks and spots.
  - Noise reduction (denoise.rs): à trous wavelets on square-root light; noise measured per layer and brightness from the photo itself (20th percentile, on six patches); garrote shrink. Colour at half size, applied as a correction to each pixel's own colour. Auto NR from ISO (+APS-C crop).
  - Speed: LibRaw built with OpenMP (decode 5.2 s → 1.4 s for 33 MP); SIMD JPEG encoder (4:4:4 at quality ≥ 90); exports run three photos at once. Full-size 24 MP export with Auto ≈ 2.2 s. Set TSEVA_TIMING=1 to print the time of each effect map.
  - GPU (gpu.rs, wgpu compute): the whole-photo blurs (sharpening, Texture) and the wavelet noise reduction run on the graphics card when the photo has ≥ 1 MP; the app shares its window's GPU connection (a second connection hung inside the app). Results match the CPU to < 1e-3 (test). Gains are modest when the CPU is idle (~15–20%; copying 130 MB each way costs ~65 ms) and large when it's busy, e.g. batch export (noise reduction 129 vs 332 ms). Any GPU failure falls back to the CPU; TSEVA_GPU=0 forces the CPU.
  - AI Denoise (nafnet.rs): NAFNet-SIDD width 32 (MIT) run by our own WGSL kernels, checked against the ONNX model (tseva-cli aicheck, max diff 0.0016); 1024 px tiles with soft overlaps, ~19 s for 33 MP on the RX 7600 XT; result kept in <data>/denoise (16-bit, ~200 MB per 33 MP photo, like LrC's DNG), mixed in at load by Amount.
  - Fixed: sliders sharing a label in one panel (Amount, Detail, Luminance, Saturation) shared an id, so all but one did nothing.
  - Not yet: the per-pixel colour work on the GPU (it would need the photo to stay on the card; ~80 ms for 33 MP on the CPU now), absolute Kelvin, face-aware auto exposure.
- **Look:** macOS-style dark theme (system font, soft greys, one blue accent), no emoji.
- **More export formats, soft proofing, HDR (2026-12-17):**
  - Export formats (Export dialog and `tseva-cli export format=…`): **AVIF** (rav1e + avif-serialize, pure Rust, no NASM; 8/10-bit 4:4:4, sRGB or Display P3 by CICP; Adobe RGB/ProPhoto are written as P3), **JPEG XL** (jixel, pure Rust, BSD/Apache: lossy by quality or lossless, 8/16-bit, any export colour space; libjxl via jpegxl-rs needs CMake, which this toolchain lacks), **linear DNG** (`tseva-develop/src/dng.rs`: 16-bit LinearRaw in linear BT.2020 with a D65 colour matrix; "With edits" = the render with an identity ProfileToneCurve, "Unedited" = the decoded photo with BaselineExposure; uncompressed, ~140 MB for 24 MP; LibRaw re-opens both with correct colour; `write_linear` is there for merge DNGs). 24 MP timings: AVIF 8.6 s, JPEG XL 3.5 s, DNG 1.5–2.7 s.
  - HDR output: AVIF and JPEG XL as BT.2020 PQ or HLG (SDR white = 203 nits), JPEG as Ultra HDR (SDR base + gain-map JPEG, MPF + Adobe hdrgm XMP; ISO 21496-1 metadata not written). 24 MP: HDR AVIF 11–15 s, JPEG XL 4.2 s, Ultra HDR 3.3 s.
  - HDR editing (`hdr.rs`, HDR button under the histogram): the photo is rendered twice, normally and at −headroom EV; near white the darker render (scaled back up) takes over, so highlights reach up to +1..+4 stops (Headroom). Every edit applies to both. SDR rendition settings (Brightness, Contrast). egui/eframe draw into an 8-bit sRGB surface, so real HDR on screen isn't feasible without forking egui-wgpu: the view shows HDR tone-mapped, the SDR rendition, or Visualize HDR (bands per stop); the histogram covers the HDR range.
  - Soft proofing (`proof.rs`, `app/proof_view.rs`, S in Edit or the Soft Proofing button): sRGB, Display P3, Adobe RGB and every RGB/CMYK/grey ICC profile in Windows' colour folder; Perceptual/Relative; Simulate Paper & Ink (absolute, paper as the background); destination (red) and monitor (blue) gamut warnings; Create Proof Copy (a virtual copy). LittleCMS (lcms2 crate, MIT) sampled into a 33³ table over ProPhoto, looked up in parallel. The monitor is taken as sRGB (the app doesn't colour-manage the display).

## Phases and milestones
Rough estimates for an AI-assisted solo build, with you testing how results look.

| Phase | Deliverable | Done when |
|---|---|---|
| **0. Setup** | Rust workspace, LibRaw bindings, CI build on Windows | A sample ARW and CR3 from each camera decode to PNG |
| **1. Fast viewer** | Import a folder, thumbnail grid, loupe view, ratings/flags/colors, keyboard shortcuts, SQLite catalog | **A 300-file folder is browsable in under 5 s; scrolling is smooth** |
| **2. Assisted culling** (main feature) | Burst grouping, face/eye/smile/sharpness scoring, best-pick view, accept/reject flow | Picks match your own choices on a test shoot most of the time |
| **3. Core editing** | GPU pipeline, basic panel, auto WB/exposure, before/after, export JPEG | Edits update in real time at preview size; exports match the preview |
| **4. Pro editing** | Curves, HSL, color grading, detail, lens correction, crop, presets, sync | A full Lightroom-style develop workflow without masks |
| **5. Masking** | Brush, gradients, AI subject/sky/person masks, healing | Local adjustments work like Lightroom's |
| **6. Polish** | Crash-safe catalog, XMP, performance work for 3k+ files, installer | Ready to use daily |

## Testing
- **Sample files:** Shoot or collect about 20 RAW files per camera (different light, ISO, portraits, bursts). Keep them out of the code repository, in a local `samples/` folder.
- **Automated tests:** Decode correctness (checksums), pipeline output stays the same (comparison against reference images), catalog stress test (10k fake entries), benchmarks run on every change.
- **Your part:** You're the judge of how edits look and whether the culling picks are good. Claude can't judge photos by eye.

## Risks
- **Color science.** Mostly solved by reuse: RawTherapee DCP profiles plus darktable's tone mapping. We can't legally copy Sony's or Canon's own looks or Adobe's profiles. Adobe profiles can still be loaded from the user's own install. Remaining work: small tuning by your eye.
- **AI model licenses.** Handled by the reuse table: only Apache/MIT models.
- **GPL obligations.** The source code must be public when the app is distributed. That's fine for a free app.
- **Size of the work.** Phases 0–3 give you a useful culling and editing app. Masking and healing are the slowest parts.

## Next step
Start **Phase 0**: set up the Rust project, connect LibRaw, and decode one sample file from each camera. Needed from you: **one RAW file from each camera** (A7 IV, A7 III, R10).

## Develop feature checklist (target: everything in Lightroom Classic's Develop module)
Rule for every item: must not slow down slider response at preview size (target under 30 ms per change), and costly spatial filters (blurs) are computed once per photo and cached, not per slider move.

| Batch | Features | Status |
|---|---|---|
| Base | Camera-matched default look, Temp/Tint, Exposure, Contrast, Highlights, Shadows, Whites, Blacks, Vibrance, Saturation, point Tone Curve (All/R/G/B), Color Mixer (H/S/L × 8), histogram, Auto, Before/After, Export JPEG | done |
| A — Basic panel complete | Profiles (Camera, Standard, Vivid, Flat), B&W, WB presets (As Shot / Auto / Daylight / Cloudy / Shade / Tungsten / Fluorescent / Flash) + eyedropper, Kelvin scale, Texture, Clarity, Dehaze, RGB readout under cursor, info overlay on the photo, Previous / Reset, zoom in Edit, Export dialog + Export with Previous, multi-select + Sync Settings | done |
| B — Look | Parametric tone curve (Highlights/Lights/Darks/Shadows + splits), Color Grading (shadows/midtones/highlights/global wheels, blending, balance), Detail (sharpening amount/radius/detail/masking, noise reduction luminance/colour), Effects (post-crop vignette, grain), Calibration (shadow tint, R/G/B primaries), B&W mix | done (sharpening and colour noise reduction on by default, as in LrC; renders 12–31 ms) |
| C — Geometry | Crop tool (R) with aspect ratios, angle, drag-to-rotate, Straighten line, constrain to image; Rotate Left/Right (Ctrl+[ / ]), Flip; Auto straighten (~50 ms); Transform (vertical/horizontal/aspect/scale/offset); manual Lens Corrections (distortion, vignetting + midpoint, red/cyan and blue/yellow fringe) | done. Still to add: lensfun lens profiles (automatic per lens), Upright auto |
| D — Workflow | History panel, snapshots, presets (save/apply, built-in set), copy/paste/sync settings across photos, virtual copies, vectorscope, Reference view | done (History tab with hover preview, saved per photo; presets preview on hover; Ctrl+Shift+C/V; Ctrl+'; click the histogram; Shift+R) |
| E — Local | Masks: Brush (K, size/feather/flow, Alt erases), Linear (M) and Radial (Shift+M) gradients, Color Range (eyedropper), Luminance Range; invert, hide, duplicate, red overlay (O); each mask has Temp, Tint, Exposure, Contrast, Highlights, Shadows, Whites, Blacks, Texture, Clarity, Dehaze, Saturation. 2–4 masks render in 8–18 ms. | done. Still to add: AI Subject / Person / Sky masks (needs model download), healing/clone/remove, red-eye |

Order requested by the user: C → E (masks) → B → D.

## Catalogs
- Named on creation (New Catalog dialog: name, location, backups, import defaults); Rename and Settings anytime (renames the file too); automatic backups when TSEVA closes (weekly or every time, last 5 kept); Import | View | Edit tabs.

## Lightroom Classic manual checklist (read 2026-12-15 from Adobe's help, every chapter)

Status: **done** = in TSEVA now · **next** = being built · **planned** = queued · **later** = outside the core (culling, editing, export); build after the core is complete.

### Library: view, cull, organise
| Feature (LrC name, shortcut) | TSEVA |
|---|---|
| Grid (G), Loupe (E), Compare (C), Survey (N), Filmstrip, zoom (Z, Ctrl +/-), info overlay (I) | done (Survey: planned) |
| Flags P/X/U, stars 0–5, colour labels 6–9; Shift+key = set and go to next; [ ] change rating | done |
| Selection: Ctrl/Shift-click, Ctrl+A, Ctrl+D deselect, / deselect active | done (/: planned) |
| Library Filter bar (\): text, attribute (flag/stars/label/edited), metadata columns; filter presets | done (grid view; text over name/keywords/title/caption/camera/lens, flag, stars, labels, edited, camera, lens, keyword, ISO and focal ranges; presets saved in the catalog; Filter menu and Best Only (now Shift+B) share it) |
| Assisted Culling (best photo picks, eyes, focus, duplicates) | done (TSEVA's own) |
| Stacks (Ctrl+G, S), auto-stack by capture time | done (Ctrl+Shift+G unstacks, expand/collapse all, auto-stack within 1–60 s, optionally also requiring a similar look (Loose / Normal / Strict), and Auto-Stack by Similarity (near-duplicates in capture order, any time apart); fingerprints (difference hash, 12x8 brightness map, colour histogram) made in parallel from the cached thumbnails with progress in the status line, kept in the catalog; collapsed stacks show the top photo with a count) |
| Collections, smart collections, Quick Collection (B), target collection | done (in the folder menu: create, rename, delete, add/remove photos, smart collections from the filter; Set as Target Collection: B adds to it, marked +; adding and removing photos undoes with Ctrl+Z) |
| Keywords (Ctrl+K), keyword sets, metadata panel, IPTC, capture-time edit, XMP sidecars (Ctrl+S) | done: Ctrl+K, keyword list with counts, keyword sets (9 keywords each, Alt+1–9 put one on or off, Alt+0 next set, editable, three starter sets), metadata panel (I: capture info, title, caption, keywords, keyword set, IPTC: headline, creator, copyright, sublocation, city, state, country), Edit Capture Time (shift by an offset, set the active photo's time with the others following, or one exact time), undo (Ctrl+Z) for keywords, text fields, collections and capture time, XMP sidecars written with Ctrl+S (IPTC fields and exif:DateTimeOriginal included; keeps other programs' fields) and read on import; IPTC Extension, metadata presets: planned |
| Virtual copies, rename, move, rotate/flip in Library, Show in Explorer, remove from catalog | done: virtual copies, right-click photo menu (rating, flag, label, copy/paste settings, apply preset, reset, reference, Show in Explorer, export, remove from catalog); rename/move: planned |
| Find duplicates, face recognition / People view, focus points view, Visual Search | done: focus points (Shift+F); Find Duplicates, People view (O), Visual Search (Ctrl+F) and Find Similar Photos (see Finding photos below) |
| Quick Develop panel in Library | planned |
| Import options: copy/move/backup, rename templates, apply preset + keywords on import, ignore duplicates | done: Import tab (cards found by DCIM), Add/Copy/Move, date folders, rename to date + number, leave out duplicates, apply preset, cull before importing, choose best after, Include Subfolders (on by default); keywords, backup copy: planned |
| Folders panel: favourites, colour labels, sync folder, missing folders | done (F7 or the folder button in the header: tree of the catalog's folders with photo counts, favourites pinned on top, colour labels, Show in Explorer, missing folders marked with Find Missing Folder / Relink, which moves every photo of the folder and its subfolders; rescan on open; Synchronize Folder: planned) |
| File formats: RAW, JPEG, PNG, TIFF, HEIC/HEIF; RAW+JPEG pairs | done: ARW, CR2, CR3, DNG, NEF, RAF through LibRaw; JPEG/PNG/TIFF through the `image` crate and HEIC/HEIF through Windows Imaging (needs the HEIF Image Extensions from the Microsoft Store; without them the photo is listed with that message). EXIF (camera, lens, ISO, shutter, aperture, focal length, date, orientation, artist, GPS) via kamadak-exif. Everything a RAW does works: thumbnails, culling, loupe, Edit (linear light with the sRGB curve undone; white balance is a relative shift, as in Lightroom), export. A JPEG/HEIC next to a RAW of the same name is treated as its sidecar (Lightroom's default). Embedded colour profiles (Display P3 HEICs, Adobe RGB TIFFs) are read as sRGB for now |
| Video in View (not Edit): MP4, MOV, M4V, AVI, MTS/M2TS, MKV through Windows Media Foundation | done: listed beside photos (catalog columns duration/crop, migrated), grid poster at 10% with duration badge and play glyph; loupe player with Space/button play-pause, scrubber, time, mute (M) and volume, frame step , and . (hardware decode, audio via Media Engine as clock); ratings/flags/labels/keywords/collections/Original export work; Edit and Develop-only actions disabled with tooltip; culling skips videos. HEVC needs the Microsoft HEVC extension |
| Camera support: every LibRaw camera (1,182 in 0.21.3), `tseva-cli cameras`, About TSEVA in the catalog menu | done: crop factor from LibRaw (35 mm focal length, else sensor format) or EXIF, name-based fallback table; no more hard-coded R10/ILCE checks |
| Embedded lens corrections beyond Sony ARW | DNG OpcodeList2/3 done (WarpRectilinear distortion + CA, FixVignetteRadial, GainMap as radial vignetting); Fuji RAF, Olympus ORF, Panasonic RW2: planned |
| Focus points beyond Sony/Canon | done: Nikon Z (AFInfo2), Fujifilm (FocusPixel), Olympus/OM (AFPointSelected, when present), Panasonic/Leica (AFPointPosition); Pentax and Nikon DSLR viewfinder points: planned |

### Develop: global
| Feature | TSEVA |
|---|---|
| Profiles (Camera, Standard, Vivid, Flat; profile browser, favourites) | done (browser: planned) |
| White balance: presets, eyedropper (W), Temp/Tint, Kelvin, Auto WB (Ctrl+Shift+U) | done |
| Tone: Exposure…Blacks, Auto (Ctrl+U), clipping preview (J), histogram dragging | done (J, histogram drag: planned) |
| Presence: Texture, Clarity, Dehaze, Vibrance, Saturation | done |
| Tone Curve: point curve RGB/R/G/B; parametric curve (Highlights/Lights/Darks/Shadows + splits); targeted adjustment | done (targeted adjustment: planned) |
| Color Mixer HSL / Color, Point Color, B&W Mix, targeted adjustment | HSL, B&W Mix done; Point Color: planned |
| Color Grading (shadows/midtones/highlights/global wheels, blending, balance) | done |
| Detail: Sharpening (amount, radius, detail, masking), Noise Reduction (luminance, colour), Denoise/Raw Details/Super Resolution (AI) | done, with Auto noise reduction by ISO and sensor size; AI Denoise done (NAFNet on the GPU, Amount slider) |
| Lens Corrections: profile (lensfun), CA removal, defringe (purple/green + eyedropper), manual distortion/vignette | manual, defringe + eyedropper done; profiles: planned |
| Transform: Upright (Auto, Level, Vertical, Full, Guided Shift+T), sliders | sliders done; Upright: planned |
| Effects: post-crop vignette (style, midpoint, roundness, feather, highlights), grain (amount/size/roughness), glow | done (glow: planned) |
| Calibration: shadows tint, R/G/B primary hue/sat | done |
| Lens Blur (AI depth) | done: Amount, bokeh Circle / Bubble / 5-Blade / Ring, Boost, Focal Range over a depth histogram (Auto, drag, Pick Alt+F), Visualize Depth (Alt+D), Focus / Blur brush (Alt+B, X swaps) |
| Before/After: \ (before only), Y left/right, Alt+Y top/bottom, Shift+Y split; copy before↔after | \ done; Y split with a draggable divider done; Alt+Y top/bottom: planned |
| History panel, Snapshots (Ctrl+N), Reset (Ctrl+Shift+R), Previous (Ctrl+Alt+V) | done (Ctrl+N new snapshot) |
| Presets: create (Ctrl+Shift+N), folders, import/export, update, ISO-adaptive; partial presets | done: folders, partial presets, hover preview, save/delete, Update with Current Settings, Import… (.lumenpreset and Lightroom .xmp: Basic, presence, HSL, B&W mix, tone curves, parametric curve, colour grading / split toning, detail, defringe, lens vignetting/distortion, transform, effects, calibration; settings without an equivalent are counted and reported), Export (one preset) and Export Folder; ISO adaptive: "Add Version for ISO N" stores this photo's settings as the version for its ISO, and applying blends the versions by each photo's ISO on a log scale (Lightroom's own ISO-adaptive .xmp presets are read as plain presets) |
| Copy/paste settings (Ctrl+Shift+C/V), Sync (Ctrl+Shift+S), Auto Sync, Match total exposures | Sync, copy/paste done; Auto Sync, match exposures: planned |
| Reference view (Shift+R), Vectorscope, soft proofing, HDR edit/export | Reference view, vectorscope done; soft proofing, HDR: later |
| Keyboard: arrow keys nudge the hovered slider, . and , cycle Basic sliders, double-click name resets, Alt-click group resets | double-click done; rest planned |

### Develop: tools
| Feature | TSEVA |
|---|---|
| Crop overlay (R): aspect presets (16 ratios + typed custom W × H, Free, Original) + lock (A), same aspect as last (Shift+A), X swap orientation (done), Alt-drag from centre, overlay grids cycled with O (thirds, grid, golden ratio, golden spiral, diagonals, triangle, aspect ratios), Shift+O rotates overlay, Ctrl+Alt+R reset | crop, aspects, angle, straighten, constrain done; lock/X/overlay cycle/Alt-drag: next |
| Straighten tool, Angle slider, Auto straighten | done |
| Masking (Shift+W): Subject, Sky, Background, People (+ body parts), Objects, Landscape, Brush (K), Linear (M), Radial (Shift+M), Color Range (Shift+J), Luminance Range (Shift+Q), Depth Range | done: Brush, Linear, Radial, Lasso (draw an outline, Alt cuts out, Shift+L), Color, Luminance, Subject, People, Sky, Background, Animals (birds and animals, detector + cut-out), Objects (box or click, MobileSAM; Alt+O), Landscape (Sky, Water, Vegetation, Mountains, Natural Ground, Artificial Ground, Architecture), Depth Range (Alt+R) |
| Mask components: Add, Subtract, Intersect; Invert, Duplicate and Invert, Rename, Hide, Delete, Delete empty masks; mask Amount (drag pin) | next |
| Gradient editing: pins (H shows/hides), drag pin to move, drag centre line to rotate, drag outer lines to widen; radial: Shift = circle, 4 handles, Shift keeps ratio, Ctrl+double-click fills the crop | next |
| Brush: A/B brushes (/), Erase (Alt), Size ([ ]), Feather (Shift+[ ]), Flow, Density, Auto Mask, Shift-drag straight line | size/feather/flow/erase done; Density, A/B, Shift-line: next; Auto Mask: planned |
| Overlay: O on/off, Shift+O colour, modes (colour, on B&W, image on black/white, white on black) | O done; colours/modes: next |
| Mask sliders: Temp, Tint, Exposure, Contrast, Highlights, Shadows, Whites, Blacks, Texture, Clarity, Dehaze, Hue, Saturation, Sharpness, Noise, Moiré, Defringe, Color tint; plus Curve, Color Grading, Grain, Glow per mask | first 12 done; Hue, Color tint: next; rest planned with batch B |
| Effect presets: Burn, Dodge, Iris Enhance, Soften Skin, Teeth Whitening; "Save Current Settings as New Preset"; saved masks; copy masks to other photos | next |
| Color Range: click, drag an area, Shift+click up to 5 samples, Alt-click removes, Refine; Luminance: drag to sample, Show Luminance Mask | single sample done; multi-sample, area sampling: next |
| AI masks follow the photo: "Update AI masks", batch apply via Sync / copy-paste | Sync done |
| Remove / Heal / Clone (Q), Content-Aware Remove; Red Eye (incl. pet eye) | done (Remove, Heal, Clone, Red Eye; auto source) |
| Generative Remove, distraction removal (people, reflections, dust) | done: Use Generative AI in Remove (Alt+G, LaMa), Detect distracting people (Alt+P), Detect dust spots (Alt+S) |
| HDR merge, Panorama merge, Flat-field correction | done (Photo Merge menu and right-click: HDR Ctrl+H, Panorama Ctrl+M, HDR Panorama, Flat-Field Correction; see Photo Merge below) |

### Export and output
| Feature | TSEVA |
|---|---|
| Export dialog: location, subfolder, naming, JPEG quality, size, overwrite rules; Export with Previous (Ctrl+Alt+Shift+E) | done |
| File formats: JPEG (quality, limit file size), TIFF 8/16-bit (none/ZIP/LZW), PNG 8/16-bit, Original (copy the RAW); colour space sRGB / Display P3 / Adobe RGB (1998) / ProPhoto RGB with a generated ICC profile embedded; resize by long edge / short edge / width & height / megapixels / percentage, don't enlarge, ppi; output sharpening (Screen / Matte / Glossy, Low / Standard / High); metadata (copyright only / all, remove location, rating, XMP); text watermark; naming templates ({name} {text} {seq} {date}); if the file exists: ask / new name / overwrite / skip; export presets; after export: show in Explorer | done (float render to the file, so 16-bit output is true 16-bit; DNG, AVIF, JPEG XL: later) |
| Publish services, Print, Book, Slideshow, Web, Map modules, cloud sync, Edit in Photoshop | later (not core) |


**Masks and speed (2026-12-16):** Brush A/B (/), Shift straight lines, Auto Mask; overlay modes
(colour, colour on B&W, image on black/white, white on black); Show Luminance Map. Animals: one
entry per animal, outlined by MobileSAM from the detector's boxes (parts boxed twice are merged),
each in its own overlay colour, toggled like People, Separate Mask per Animal. AI masks are saved
in the data folder (`aimasks/`), so reopening a photo doesn't search it again. The last 6 photos
stay loaded (2 with full size); the full size loads in the background 0.7 s after opening, so zoom
is instant. Dark window title bar on Windows. Not yet: blurry background animals the detector
misses.

Lens profiles (2026-12-17): Enable Profile Corrections in Lens Corrections applies the lens curves Sony stores in every ARW (distortion, vignetting, colour fringes), so the Sigma 100-400 is corrected without a lensfun entry. Canon CR3 files carry no such data.
Point Color (2026-12-17): eyedropper in the Color Mixer picks a colour; Hue/Sat/Lum shift and Range change only that colour, mostly by hue. Render timings (tseva-cli renderbench): preview 10-40 ms, full 24 MP 0.17-0.63 s.

Lens defaults: Lens Corrections > Save as Lens Default stores the manual Distortion, Vignetting, Midpoint and fringe values per lens name (data dir lens_defaults.txt). Never-edited photos and Reset start from them; meant for lenses with no profile in the RAW (Canon R10 CR3 with Yongnuo lenses).

Finding photos (2026-12-18), catalog version 4 (people.rs in tseva-catalog: file_hashes, face_scans, faces, people, face_rejects, clip_embeddings):
- Find Duplicates (Library menu): photos shown or the whole catalog; exact copies = same size and BLAKE3 hash (only same-size files are read; hashes kept), near-duplicates = the auto-stack fingerprints (Loose/Normal/Strict, any time apart, compared one photo per exact group). Review dialog with a choice per photo: Keep (best by stars, pick, edited, size), Reject (default for look-alikes), Remove from Catalog (default for exact copies; files stay), Move to Recycle Bin (only when picked, confirmed again; the XMP sidecar goes too).
- People (O, header button, Library menu): Find Faces in Photos Shown / All Photos, or new imports (option), in the background with progress and Stop. YuNet on the 1200 px preview plus 2x2 tiles, SFace (Apache-2.0, OpenCV zoo) 128-number descriptions, a 128 px face crop kept in the catalog. Unnamed faces grouped by average-linkage (cosine 0.45); type a name on a group (or open it and untick faces first). Faces like a named person's average (0.52) are suggested: Yes / No / Yes to All / None of These; No is remembered. A named person is a keyword on their photos; clicking a card shows their photos from every folder. Rename (merges with an existing name) and Forget. 46 R10 photos: 132 faces in ~6 s (6 threads, ~0.6 s per photo per thread). Faces never leave the PC.
- Visual Search (Ctrl+F, header Search button): OpenAI CLIP ViT-B/32 (MIT; fp32 ONNX by Xenova; the 8-bit export ran 25x slower in tract) with our own BPE tokenizer; searches the photos shown, best match first (within 0.035 of the best score), Esc / Back to All Photos returns. Right-click > Find Similar Photos ranks by image description (cosine >= 0.82). Descriptions made once per photo from the cached thumbnail (~0.15 s each), kept in the catalog. Text ~0.12 s.
- tseva-cli faces <folder> [n] and vsearch <folder> <text>... time and check both models.

AI editing (2026-12-18): one depth map per photo (Depth Anything V2 Small, ~1.3-1.7 s on the CPU with tract, edges snapped to the photo, saved in aimasks/) feeds Lens Blur and the Depth Range mask. Lens Blur gathers over the bokeh shape on a copy whose biggest blur is ~14 px (the same for preview and export, so they match), with occlusion (what's behind a sharp subject can't spill over it), then blends back by each pixel's blur, so in-focus detail is full size; 1.5 MP preview ~150 ms the first time, then the cached result (CPU, rayon; no WGSL kernel needed so far). Generative Remove: LaMa big-lama (Apache-2.0) on a 512 square around each stroke, at least 512 full-size pixels wide (so small strokes are filled at full resolution), ~10-12 s per stroke on the CPU, run in the background from the full-size photo and saved (aimasks/*.lumfill); MI-GAN (MIT, ~1.8 s) is used instead when fetched with -SmallInpaint. Detect distracting people proposes the people under 40% of the biggest one's size; Detect dust spots finds small dark round blobs on smooth areas (no AI). Objects: MobileSAM from a box or a click (embedding reused per photo). Landscape: DETR panoptic, one run (~6 s) gives all seven kinds. Models: SHA-256 in scripts/fetch-models.ps1 (depth afb6a5c2…, LaMa 1faef530…, DETR f41a80cd…, MI-GAN 593eba0b…). Try them on one photo with `tseva-cli aitry <raw> <outdir>`.

Photo Merge (2026-12-18, crate tseva-merge): HDR (2-9 brackets; Harris corners + steered BRIEF, RANSAC similarity, then sub-pixel patch matching at half size; exposures measured from the photos; weighted by exposure and how well exposed each pixel is; Deghost None/Low/Medium/High with overlay), Panorama (all-pairs matching, RANSAC homographies, focal length from them, rotations from a spanning tree + bundle adjustment, horizon straightened, exposure evened out; Spherical/Cylindrical/Perspective or Auto Select; feathered seams; Boundary Warp, Fill Edges (push-pull), Auto Crop), HDR Panorama (bracket sets found by exposure pattern), Flat-Field Correction (profile per camera/lens/focal length/aperture from a white-card photo, saved in <data>/flatfield, corrects vignetting and colour shading). Preview dialog, merges in the background with a progress card and Cancel. Results are linear 16-bit float DNGs (tiled, Deflate + floating-point predictor, sRGB primaries, ColorMatrix for other apps) next to the sources, added to the catalog, optionally stacked, Auto Settings optional; TSEVA reads them itself (tseva-raw dng.rs) and edits them like RAWs. Timings: 3 x 24 MP HDR merge 2.9 s + 1.9 s to write; 3-frame pano at half size 0.4 s. Tested on synthetic sets made from real RAWs (tseva-cli merge synth); not yet tested on real brackets or real panoramas (none in samples/).
