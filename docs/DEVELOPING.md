# TSEVA

A fast, free RAW photo editor with assisted culling. See [PLAN.md](../PLAN.md).

## Layout
- `crates/tseva-app`: the viewer (`lumen.exe`): grid, loupe, 1:1 zoom, ratings, flags, colour labels
- `crates/tseva-cull`: assisted culling: sharpness/exposure measurements, burst grouping, best-shot ranking
- `crates/tseva-develop`: the editing pipeline (RAW → white balance, exposure, tone curve, colour; auto WB/tone; JPEG export)
- `crates/tseva-ai`: local face/eye/smile/subject models (run with tract, pure Rust); fetch them with `scripts/fetch-models.ps1`
- `crates/tseva-catalog`: SQLite catalog (metadata, ratings, flags, labels, analysis results)
- `crates/tseva-preview`: thumbnails and screen previews from embedded JPEGs, with a disk cache
- `crates/tseva-raw`: our own thin wrapper around LibRaw (C++ shim + safe Rust API)
- `crates/tseva-cli`: developer tool for decoding, previewing, and benchmarking

Build output goes to `C:/Users/User/.cache/lumen-target` (see `.cargo/config.toml`):
inside the project folder the paths get too long for Windows.

## Viewer shortcuts
Every action also has a button in the toolbar under the top bar: Choose best photos, ★ Best only,
Undo/Redo, previous/next, Pick/Reject/Unflag, stars (click the current star again to clear), colour labels,
Fit/100%/−/+, and Accept suggestion when the selected photo is part of a burst.

Culling runs only when you press **Choose Best Photos**. It groups bursts and picks the best frame of each
(sharpness on the subject, eyes open, smiles, exposure), then switches the grid to **Best Only**: just the
photos marked Best (single shots are hidden). Grid badges show "BEST of N" and "EYES CLOSED"; hover a photo
for the reasons.

| Key | Action |
|---|---|
| ← → ↑ ↓, Home, End | Move |
| G | Grid |
| C | Choose best photos |
| B | Best Only on/off |
| D | Edit view (sliders, Auto, Before, Export JPEG) |
| \\ | Before / after (Edit view) |
| Ctrl+Z / Ctrl+Y (or Ctrl+Shift+Z) | Undo / redo ratings, flags and labels |
| A | Accept suggestion for the selected burst (best → Pick, rest → Rejected) |
| Esc | Back from the loupe to the previous view |
| E / Enter / double-click | Loupe |
| Space | Toggle grid / loupe |
| Click or Z (loupe) | Jump to 100% at that spot; click again to fit |
| Ctrl + mouse wheel | Zoom in/out around the cursor (fit … 800%); in the grid, resizes thumbnails |
| Ctrl + / Ctrl − / Ctrl+0 | Zoom in / out / fit |
| Drag, or mouse wheel (zoomed) | Move around the photo |
| P / X / U | Pick / reject / unflag |
| 0–5 | Star rating |
| 6 7 8 9 | Red / yellow / green / blue label (press again to clear) |
| Ctrl+O | Open folder |

Data (catalog + thumbnail cache) lives in `%LOCALAPPDATA%\TSEVA`, or `$TSEVA_DATA_DIR` if set.
- `third_party/LibRaw`: fetched by `scripts/fetch-libraw.ps1` (not committed)
- `samples/`: your own RAW test files (not committed)

## Build (Windows)
Requirements: Rust (rustup), Visual Studio 2022 with C++ tools, git.

```powershell
./scripts/fetch-libraw.ps1
cargo build --release
```

## Try it
```powershell
cargo run --release -p tseva-cli -- info samples/a7iv.ARW
cargo run --release -p tseva-cli -- preview samples/r10.CR3 out/r10_preview.jpg
cargo run --release -p tseva-cli -- decode samples/a7iii.ARW out/a7iii.png --half
cargo run --release -p tseva-cli -- bench samples
```
