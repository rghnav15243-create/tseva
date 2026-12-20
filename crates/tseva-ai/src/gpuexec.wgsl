// Kernels for running ONNX graphs on the graphics card (see gpuexec.rs). Tensors are plain
// row-major f32 arrays. Every kernel reads its settings from one uniform block of 48 words.

struct P { u: array<vec4<u32>, 12> }
@group(0) @binding(0) var<uniform> p: P;
@group(0) @binding(1) var<storage, read> a: array<f32>;
@group(0) @binding(2) var<storage, read> b: array<f32>;
@group(0) @binding(3) var<storage, read> c: array<f32>;
@group(0) @binding(4) var<storage, read_write> o: array<f32>;

fn U(i: u32) -> u32 { return p.u[i >> 2u][i & 3u]; }
fn F(i: u32) -> f32 { return bitcast<f32>(U(i)); }
fn flat(id: vec3<u32>) -> u32 { return id.x + id.y * 16776960u; }

// Element-wise binary operation with broadcasting.
// U0 count, U1 op, U2/3/4 offsets of a/b/o, U8..13 dims, U14..19 strides of a, U20..25 of b.
@compute @workgroup_size(256)
fn bin(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = flat(id);
    if (i >= U(0u)) { return; }
    var rem = i;
    var ia = U(2u);
    var ib = U(3u);
    for (var j = 0u; j < 6u; j++) {
        let k = 5u - j;
        let d = U(8u + k);
        let q = rem / d;
        let x = rem - q * d;
        rem = q;
        ia += x * U(14u + k);
        ib += x * U(20u + k);
    }
    let x = a[ia];
    let y = b[ib];
    var r = 0.0;
    switch (U(1u)) {
        case 0u: { r = x + y; }
        case 1u: { r = x - y; }
        case 2u: { r = x * y; }
        case 3u: { r = x / y; }
        case 4u: { r = max(x, y); }
        case 5u: { r = min(x, y); }
        default: { if (y == 2.0) { r = x * x; } else { r = pow(x, y); } }
    }
    o[U(4u) + i] = r;
}

fn erf_(x: f32) -> f32 {
    let ax = abs(x);
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t * exp(-ax * ax);
    return select(-y, y, x >= 0.0);
}

// Element-wise unary operation. U0 count, U1 op.
@compute @workgroup_size(256)
fn un(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = flat(id);
    if (i >= U(0u)) { return; }
    let x = a[i];
    var r = 0.0;
    switch (U(1u)) {
        case 0u: { r = 0.5 * x * (1.0 + erf_(x * 0.70710678)); }
        case 1u: { r = 1.0 / (1.0 + exp(-x)); }
        case 2u: { r = -x; }
        case 3u: { r = 1.0 / x; }
        case 4u: { r = sin(x); }
        case 5u: { r = cos(x); }
        case 6u: { r = sqrt(x); }
        case 7u: { r = exp(x); }
        case 8u: { r = tanh(x); }
        case 9u: { r = abs(x); }
        case 10u: { r = erf_(x); }
        case 11u: { r = x * x; }
        default: { r = x; }
    }
    o[i] = r;
}

// Strided copy: o[dst + Σ i·so] = a[src + Σ i·sa] over dims (permute, slice, concat, broadcast).
// U0 count, U2 src offset, U3 dst offset, U8..13 dims, U14..19 src strides, U26..31 dst strides.
// Strides may be negative (two's complement wraps correctly).
@compute @workgroup_size(256)
fn copy(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = flat(id);
    if (i >= U(0u)) { return; }
    var rem = i;
    var ia = U(2u);
    var io = U(3u);
    for (var j = 0u; j < 6u; j++) {
        let k = 5u - j;
        let d = U(8u + k);
        let q = rem / d;
        let x = rem - q * d;
        rem = q;
        ia += x * U(14u + k);
        io += x * U(26u + k);
    }
    o[io] = a[ia];
}

// Padding with a constant (U1 = 0, value F2), by reflection (1) or by repeating the edge (2).
// U0 count, U8..13 output dims, U14..19 input dims, U20..25 padding before.
@compute @workgroup_size(256)
fn pad(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = flat(id);
    if (i >= U(0u)) { return; }
    var rem = i;
    var src = 0u;
    var mul = 1u;
    var inside = true;
    for (var j = 0u; j < 6u; j++) {
        let k = 5u - j;
        let d = U(8u + k);
        let q = rem / d;
        var x = i32(rem - q * d) - i32(U(20u + k));
        rem = q;
        let n = i32(U(14u + k));
        if (x < 0 || x >= n) {
            if (U(1u) == 1u) {
                if (x < 0) { x = -x; }
                if (x >= n) { x = 2 * (n - 1) - x; }
            } else if (U(1u) == 2u) {
                x = clamp(x, 0, n - 1);
            } else {
                inside = false;
            }
        }
        src += u32(max(x, 0)) * mul;
        mul *= u32(n);
    }
    o[i] = select(F(2u), a[src], inside);
}

var<workgroup> As: array<f32, 1024>;
var<workgroup> Bs: array<f32, 1024>;

// Batched matrix product o[b, m, n] = Σk a[b, m, k]·b[b, k, n] with arbitrary strides, in 64×64
// tiles. U0 M, U1 N, U2 K; U4 a offset, U5/6/7 a strides (batch, m, k); U8 b offset,
// U9/10/11 b strides (batch, k, n); U12 o offset, U13/14/15 o strides (batch, m, n);
// U16 flags (1: a has m contiguous, 2: b has k contiguous).
@compute @workgroup_size(16, 16)
fn bmm(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let M = U(0u);
    let N = U(1u);
    let K = U(2u);
    let aoff = U(4u) + wg.z * U(5u);
    let am = U(6u);
    let ak = U(7u);
    let boff = U(8u) + wg.z * U(9u);
    let bk = U(10u);
    let bn = U(11u);
    let flags = U(16u);
    let n0 = wg.x * 64u;
    let m0 = wg.y * 64u;
    let t = l.y * 16u + l.x;
    var acc: array<f32, 16>;
    for (var k0 = 0u; k0 < K; k0 += 16u) {
        for (var r = 0u; r < 4u; r++) {
            let e = t + r * 256u;
            var ka = e % 16u;
            var ma = e / 16u;
            if ((flags & 1u) != 0u) { ma = e % 64u; ka = e / 64u; }
            var av = 0.0;
            if (m0 + ma < M && k0 + ka < K) { av = a[aoff + (m0 + ma) * am + (k0 + ka) * ak]; }
            As[ka * 64u + ma] = av;
            var kb = e / 64u;
            var nb = e % 64u;
            if ((flags & 2u) != 0u) { kb = e % 16u; nb = e / 16u; }
            var bv = 0.0;
            if (n0 + nb < N && k0 + kb < K) { bv = b[boff + (k0 + kb) * bk + (n0 + nb) * bn]; }
            Bs[kb * 64u + nb] = bv;
        }
        workgroupBarrier();
        for (var k = 0u; k < 16u; k++) {
            var av: array<f32, 4>;
            var bv: array<f32, 4>;
            for (var j = 0u; j < 4u; j++) {
                av[j] = As[k * 64u + l.y + j * 16u];
                bv[j] = Bs[k * 64u + l.x + j * 16u];
            }
            for (var i = 0u; i < 4u; i++) {
                for (var j = 0u; j < 4u; j++) { acc[i * 4u + j] += av[i] * bv[j]; }
            }
        }
        workgroupBarrier();
    }
    let ooff = U(12u) + wg.z * U(13u);
    for (var i = 0u; i < 4u; i++) {
        let m = m0 + l.y + i * 16u;
        if (m >= M) { continue; }
        for (var j = 0u; j < 4u; j++) {
            let n = n0 + l.x + j * 16u;
            if (n >= N) { continue; }
            o[ooff + m * U(14u) + n * U(15u)] = acc[i * 4u + j];
        }
    }
}

// Convolution (one group) as a tiled product: o[co, y, x] = bias + Σ w[co, ci, ky, kx]·in[ci, …].
// a = input, b = weights (O, I, kh, kw), c = bias. U0 cout, U1 oh·ow, U2 cin·kh·kw, U3 ih, U4 iw,
// U5 ow, U6 kh, U7 kw, U8/9 stride y/x, U10/11 padding y/x, U12/13 dilation y/x, U14 has bias, U15/16 batch strides of input / output (workgroup z = batch).
@compute @workgroup_size(16, 16)
fn conv(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let M = U(0u);
    let N = U(1u);
    let K = U(2u);
    let ih = i32(U(3u));
    let iw = i32(U(4u));
    let ow = U(5u);
    let kh = U(6u);
    let kw = U(7u);
    let kk = kh * kw;
    let n0 = wg.x * 64u;
    let m0 = wg.y * 64u;
    let ibase = wg.z * U(15u);
    let t = l.y * 16u + l.x;
    var acc: array<f32, 16>;
    for (var k0 = 0u; k0 < K; k0 += 16u) {
        for (var r = 0u; r < 4u; r++) {
            let e = t + r * 256u;
            let ka = e % 16u;
            let ma = e / 16u;
            var av = 0.0;
            if (m0 + ma < M && k0 + ka < K) { av = b[(m0 + ma) * K + k0 + ka]; }
            As[ka * 64u + ma] = av;
            let kb = e / 64u;
            let nb = e % 64u;
            var bv = 0.0;
            let k = k0 + kb;
            let n = n0 + nb;
            if (n < N && k < K) {
                let ci = k / kk;
                let rr = k - ci * kk;
                let ky = rr / kw;
                let kx = rr - ky * kw;
                let oy = n / ow;
                let ox = n - oy * ow;
                let iy = i32(oy * U(8u) + ky * U(12u)) - i32(U(10u));
                let ix = i32(ox * U(9u) + kx * U(13u)) - i32(U(11u));
                if (iy >= 0 && iy < ih && ix >= 0 && ix < iw) { bv = a[ibase + (ci * u32(ih) + u32(iy)) * u32(iw) + u32(ix)]; }
            }
            Bs[kb * 64u + nb] = bv;
        }
        workgroupBarrier();
        for (var k = 0u; k < 16u; k++) {
            var av: array<f32, 4>;
            var bv: array<f32, 4>;
            for (var j = 0u; j < 4u; j++) {
                av[j] = As[k * 64u + l.y + j * 16u];
                bv[j] = Bs[k * 64u + l.x + j * 16u];
            }
            for (var i = 0u; i < 4u; i++) {
                for (var j = 0u; j < 4u; j++) { acc[i * 4u + j] += av[i] * bv[j]; }
            }
        }
        workgroupBarrier();
    }
    for (var i = 0u; i < 4u; i++) {
        let m = m0 + l.y + i * 16u;
        if (m >= M) { continue; }
        var bias = 0.0;
        if (U(14u) != 0u) { bias = c[m]; }
        for (var j = 0u; j < 4u; j++) {
            let n = n0 + l.x + j * 16u;
            if (n >= N) { continue; }
            o[wg.z * U(16u) + m * N + n] = acc[i * 4u + j] + bias;
        }
    }
}

// Grouped (depthwise) convolution, one thread per output value.
// U0 count, U1 cout, U2 cin per group, U3 ih, U4 iw, U5 oh, U6 ow, U7 kh, U8 kw, U9/10 stride,
// U11/12 padding, U13/14 dilation, U15 has bias, U16 cout per group.
@compute @workgroup_size(256)
fn gconv(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = flat(id);
    if (i >= U(0u)) { return; }
    let ow = U(6u);
    let ohw = U(5u) * ow;
    let co = i / ohw;
    let px = i - co * ohw;
    let oy = px / ow;
    let ox = px - oy * ow;
    let cpg = U(2u);
    let g = co / U(16u);
    let kh = U(7u);
    let kw = U(8u);
    let ih = i32(U(3u));
    let iw = i32(U(4u));
    var acc = 0.0;
    if (U(15u) != 0u) { acc = c[co]; }
    for (var ci = 0u; ci < cpg; ci++) {
        let ic = g * cpg + ci;
        for (var ky = 0u; ky < kh; ky++) {
            let iy = i32(oy * U(9u) + ky * U(13u)) - i32(U(11u));
            if (iy < 0 || iy >= ih) { continue; }
            for (var kx = 0u; kx < kw; kx++) {
                let ix = i32(ox * U(10u) + kx * U(14u)) - i32(U(12u));
                if (ix < 0 || ix >= iw) { continue; }
                acc += b[((co * cpg + ci) * kh + ky) * kw + kx] * a[(ic * u32(ih) + u32(iy)) * u32(iw) + u32(ix)];
            }
        }
    }
    o[i] = acc;
}

// Transposed convolution (one group), one thread per output value.
// U0 count, U1 cin, U2 cout, U3 ih, U4 iw, U5 oh, U6 ow, U7 kh, U8 kw, U9/10 stride, U11/12 padding,
// U13/14 dilation, U15 has bias, U16 weights are (I, O, kh, kw) instead of (O, I, kh, kw).
@compute @workgroup_size(256)
fn deconv(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = flat(id);
    if (i >= U(0u)) { return; }
    let ow = U(6u);
    let ohw = U(5u) * ow;
    let co = i / ohw;
    let px = i - co * ohw;
    let oy = i32(px / ow);
    let ox = i32(px - u32(oy) * ow);
    let cin = U(1u);
    let cout = U(2u);
    let ih = i32(U(3u));
    let iw = i32(U(4u));
    let kh = U(7u);
    let kw = U(8u);
    var acc = 0.0;
    if (U(15u) != 0u) { acc = c[co]; }
    for (var ky = 0u; ky < kh; ky++) {
        let ty = oy + i32(U(11u)) - i32(ky * U(13u));
        if (ty < 0 || ty % i32(U(9u)) != 0) { continue; }
        let iy = ty / i32(U(9u));
        if (iy >= ih) { continue; }
        for (var kx = 0u; kx < kw; kx++) {
            let tx = ox + i32(U(12u)) - i32(kx * U(14u));
            if (tx < 0 || tx % i32(U(10u)) != 0) { continue; }
            let ix = tx / i32(U(10u));
            if (ix >= iw) { continue; }
            for (var ci = 0u; ci < cin; ci++) {
                var wi = (co * cin + ci) * kh * kw + ky * kw + kx;
                if (U(16u) != 0u) { wi = (ci * cout + co) * kh * kw + ky * kw + kx; }
                acc += b[wi] * a[(ci * u32(ih) + u32(iy)) * u32(iw) + u32(ix)];
            }
        }
    }
    o[i] = acc;
}

// Max pooling over (planes, ih, iw). U0 count, U1 ih, U2 iw, U3 oh, U4 ow, U5/6 kernel,
// U7/8 stride, U9/10 padding.
@compute @workgroup_size(256)
fn maxpool(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = flat(id);
    if (i >= U(0u)) { return; }
    let ow = U(4u);
    let ohw = U(3u) * ow;
    let pl = i / ohw;
    let px = i - pl * ohw;
    let oy = px / ow;
    let ox = px - oy * ow;
    let ih = i32(U(1u));
    let iw = i32(U(2u));
    var best = -3.4e38;
    for (var ky = 0u; ky < U(5u); ky++) {
        let iy = i32(oy * U(7u) + ky) - i32(U(9u));
        if (iy < 0 || iy >= ih) { continue; }
        for (var kx = 0u; kx < U(6u); kx++) {
            let ix = i32(ox * U(8u) + kx) - i32(U(10u));
            if (ix < 0 || ix >= iw) { continue; }
            best = max(best, a[(pl * u32(ih) + u32(iy)) * u32(iw) + u32(ix)]);
        }
    }
    o[i] = best;
}

// Resize of the last two axes. U0 count, U1 planes, U2 ih, U3 iw, U4 oh, U5 ow,
// U6 interpolation (0 nearest floor, 1 nearest round half up, 2 linear),
// U7 coordinates (0 half pixel, 1 align corners, 2 asymmetric, 3 pytorch half pixel),
// F8 scale y (out / in), F9 scale x.
fn src_coord(x: u32, scale: f32, n_in: u32, n_out: u32) -> f32 {
    switch (U(7u)) {
        case 0u: { return (f32(x) + 0.5) / scale - 0.5; }
        case 1u: { return select(0.0, f32(x) * f32(n_in - 1u) / f32(n_out - 1u), n_out > 1u); }
        case 2u: { return f32(x) / scale; }
        default: { return select(0.0, (f32(x) + 0.5) / scale - 0.5, n_out > 1u); }
    }
}

@compute @workgroup_size(256)
fn resize(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = flat(id);
    if (i >= U(0u)) { return; }
    let ih = U(2u);
    let iw = U(3u);
    let oh = U(4u);
    let ow = U(5u);
    let ohw = oh * ow;
    let pl = i / ohw;
    let px = i - pl * ohw;
    let oy = px / ow;
    let ox = px - oy * ow;
    let base = pl * ih * iw;
    let fy = src_coord(oy, F(8u), ih, oh);
    let fx = src_coord(ox, F(9u), iw, ow);
    if (U(6u) == 2u) {
        let y0f = floor(fy);
        let x0f = floor(fx);
        let wy = fy - y0f;
        let wx = fx - x0f;
        let y0 = u32(clamp(i32(y0f), 0, i32(ih) - 1));
        let y1 = u32(clamp(i32(y0f) + 1, 0, i32(ih) - 1));
        let x0 = u32(clamp(i32(x0f), 0, i32(iw) - 1));
        let x1 = u32(clamp(i32(x0f) + 1, 0, i32(iw) - 1));
        let top = a[base + y0 * iw + x0] * (1.0 - wx) + a[base + y0 * iw + x1] * wx;
        let bot = a[base + y1 * iw + x0] * (1.0 - wx) + a[base + y1 * iw + x1] * wx;
        o[i] = top * (1.0 - wy) + bot * wy;
    } else {
        var sy = floor(fy);
        var sx = floor(fx);
        if (U(6u) == 1u) {
            sy = floor(fy + 0.5);
            sx = floor(fx + 0.5);
        }
        let y = u32(clamp(i32(sy), 0, i32(ih) - 1));
        let x = u32(clamp(i32(sx), 0, i32(iw) - 1));
        o[i] = a[base + y * iw + x];
    }
}

var<workgroup> red: array<f32, 256>;

fn reduce_sum(v: f32, t: u32) -> f32 {
    red[t] = v;
    workgroupBarrier();
    for (var s = 128u; s > 0u; s >>= 1u) {
        if (t < s) { red[t] += red[t + s]; }
        workgroupBarrier();
    }
    let r = red[0];
    workgroupBarrier();
    return r;
}

fn reduce_max(v: f32, t: u32) -> f32 {
    red[t] = v;
    workgroupBarrier();
    for (var s = 128u; s > 0u; s >>= 1u) {
        if (t < s) { red[t] = max(red[t], red[t + s]); }
        workgroupBarrier();
    }
    let r = red[0];
    workgroupBarrier();
    return r;
}

// Softmax (U3 = 0) or normalisation to zero mean and unit variance (U3 = 1) along one axis,
// one workgroup per row. U0 rows, U1 length, U2 inner stride, F4 epsilon.
@compute @workgroup_size(256)
fn rows(@builtin(workgroup_id) wg: vec3<u32>, @builtin(local_invocation_id) l: vec3<u32>) {
    let row = wg.x + wg.y * 65535u;
    if (row >= U(0u)) { return; }
    let n = U(1u);
    let inner = U(2u);
    let base = (row / inner) * n * inner + row % inner;
    let t = l.x;
    if (U(3u) == 0u) {
        var m = -3.4e38;
        for (var j = t; j < n; j += 256u) { m = max(m, a[base + j * inner]); }
        m = reduce_max(m, t);
        var s = 0.0;
        for (var j = t; j < n; j += 256u) { s += exp(a[base + j * inner] - m); }
        s = reduce_sum(s, t);
        for (var j = t; j < n; j += 256u) { o[base + j * inner] = exp(a[base + j * inner] - m) / s; }
    } else {
        var s = 0.0;
        for (var j = t; j < n; j += 256u) { s += a[base + j * inner]; }
        let mean = reduce_sum(s, t) / f32(n);
        var v = 0.0;
        for (var j = t; j < n; j += 256u) {
            let d = a[base + j * inner] - mean;
            v += d * d;
        }
        let r = 1.0 / sqrt(reduce_sum(v, t) / f32(n) + F(4u));
        for (var j = t; j < n; j += 256u) { o[base + j * inner] = (a[base + j * inner] - mean) * r; }
    }
}
