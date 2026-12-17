import numpy as np, colorsys
from PIL import Image
N = 1024
y, x = np.mgrid[0:N, 0:N].astype(np.float32) / N
def smooth(e0, e1, v):
    t = np.clip((v - e0) / (e1 - e0), 0, 1); return t * t * (3 - 2 * t)
cx, cy = x - 0.5, y - 0.5
r = 0.44
d = (np.abs(cx) / r) ** 5 + (np.abs(cy) / r) ** 5
alpha = 1 - smooth(0.985, 1.0, d)
top = np.array([0.12, 0.13, 0.17]); bot = np.array([0.04, 0.04, 0.06])
img = top * (1 - y[..., None]) + bot * y[..., None]
# Colour ring: hue around the circle, light in the middle fading to the ring.
ang = (np.arctan2(cy, cx) / (2 * np.pi) + 0.25) % 1.0
rad = np.sqrt(cx ** 2 + cy ** 2)
hsv = np.vectorize(lambda h: 0)  # placeholder
h6 = ang * 6
c = np.stack([np.clip(np.abs(h6 - 3) - 1, 0, 1), np.clip(2 - np.abs(h6 - 2), 0, 1), np.clip(2 - np.abs(h6 - 4), 0, 1)], -1)
c = 0.15 + 0.85 * c  # soften
R0, R1 = 0.10, 0.30
ring = smooth(R0 - 0.06, R0 + 0.10, rad) * (1 - smooth(R1 - 0.015, R1 + 0.012, rad))
core = 1 - smooth(0.0, R0 + 0.10, rad)
glow = np.exp(-((rad - R1).clip(0) / 0.06) ** 2) * 0.35 * (rad > R1)
white = np.array([1.0, 0.98, 0.95])
disc = 1 - smooth(R1 - 0.004, R1 + 0.004, rad)
col = c * ring[..., None] + white * core[..., None]
col = col / np.maximum(1, col.max(-1, keepdims=True))
img = img * (1 - disc[..., None]) + col * disc[..., None] + c * glow[..., None]
img = np.clip(img, 0, 1)
rgba = np.dstack([img, alpha]) * 255
im = Image.fromarray(rgba.astype(np.uint8), 'RGBA')
im.save('tseva-1024.png'); im.resize((256, 256), Image.LANCZOS).save('tseva-256.png')
im.save('tseva.ico', sizes=[(16,16),(24,24),(32,32),(48,48),(64,64),(128,128),(256,256)])
sheet = Image.new('RGBA', (16+24+32+48+64+256+20*6, 256), (240,240,240,255)); xx = 4
for s in (16,24,32,48,64,256):
    sheet.alpha_composite(im.resize((s,s), Image.LANCZOS), (xx, 256-s)); xx += s + 20
sheet.save('tseva-sizes.png'); print('ok')
