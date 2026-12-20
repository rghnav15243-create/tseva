# TSEVA

A free photo organiser and RAW editor for Windows that picks your best shots for you.

TSEVA brings in your RAW photos, groups bursts and finds the sharpest frame with open eyes in each one, and gives you a full editor to finish them: light and colour, AI masks, Remove, Lens Blur, Denoise, HDR and Panorama merge, 43 presets, Lightroom preset and `.cube` LUT import, and LUT export so your videos can match your photos. Everything runs on your own PC. Nothing is uploaded.

Website: https://tseva.tseva-app.workers.dev

## Download

Get the installer from the [latest release](../../releases/latest).

- Windows, 64-bit
- About 1.3 GB, AI models included
- Installs for your account only, no administrator rights needed
- The Magnets extension is optional: untick it in the installer, or add or remove it later from About, Extensions

## Building from source

TSEVA is written in Rust. You need a recent stable Rust toolchain, a C++ compiler (Visual Studio Build Tools) and LibRaw, which `scripts/fetch-libraw.ps1` downloads into `third_party/LibRaw`. Then:

```
cargo build --release -p tseva-app
```

The AI models are not stored in this repository; fetch them with `scripts/fetch-models.ps1`. See [docs/DEVELOPING.md](docs/DEVELOPING.md) for the layout of the code and [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) for the libraries and models TSEVA uses.

## Support

Press F1 in the app for the manual. Report bugs to @roi_newman.

## Licence

TSEVA is free software under the GNU General Public License, version 3 or later.
