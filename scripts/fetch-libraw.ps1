# Downloads the LibRaw source (LGPL/CDDL) that tseva-raw compiles in.
# 0.21.x supports the Sony A7 III / A7 IV (incl. lossless compressed ARW) and Canon R10 (CR3).
$ErrorActionPreference = 'Stop'
$tag  = '0.21.3'
$dest = Join-Path $PSScriptRoot '..\third_party\LibRaw'
if (Test-Path (Join-Path $dest 'libraw\libraw.h')) { Write-Output "LibRaw already present at $dest"; exit 0 }
git clone --depth 1 --branch $tag https://github.com/LibRaw/LibRaw.git $dest
Write-Output "LibRaw $tag fetched into $dest"
