// Rustyveg — render passes: reduction, Pan/Crop, fades, transitions, compositing, effects.
// Each pass reproduces the CPU function of the same name (see the comments).

// --- Image -----------------------------------------------------------------------------------

/// `Frame::downscale`: area average.
@compute @workgroup_size(16, 16)
fn downscale(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let sx = f32(a_w()) / f32(out_w());
    let sy = f32(a_h()) / f32(out_h());
    let x0 = u32(f32(id.x) * sx);
    var x1 = max(u32(f32(id.x + 1u) * sx), 1u);
    let y0 = u32(f32(id.y) * sy);
    var y1 = max(u32(f32(id.y + 1u) * sy), 1u);
    x1 = min(max(x1, x0 + 1u), a_w());
    y1 = min(max(y1, y0 + 1u), a_h());
    var acc = vec4<f32>(0.0);
    for (var y = y0; y < y1; y++) {
        for (var x = x0; x < x1; x++) {
            acc += img_a[y * a_w() + x];
        }
    }
    img_out[id.y * out_w() + id.x] = acc * (1.0 / f32((x1 - x0) * (y1 - y0)));
}

/// `pancrop::render_rect`: the frame placed in the output, supersampled n × n.
/// K: sx, sy, sin, cos, center x, center y, n.
@compute @workgroup_size(16, 16)
fn place(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let sx = pf(K);
    let sy = pf(K + 1u);
    let sn = pf(K + 2u);
    let cs = pf(K + 3u);
    let cx = pf(K + 4u);
    let cy = pf(K + 5u);
    let n = pu(K + 6u);
    let inv_n = 1.0 / f32(n);
    let weight = 1.0 / f32(n * n);
    let half_w = f32(out_w()) / 2.0;
    let half_h = f32(out_h()) / 2.0;
    var acc = vec4<f32>(0.0);
    for (var j = 0u; j < n; j++) {
        let dy = (f32(id.y) + (f32(j) + 0.5) * inv_n - half_h) / sy;
        for (var i = 0u; i < n; i++) {
            let dx = (f32(id.x) + (f32(i) + 0.5) * inv_n - half_w) / sx;
            let x = cx + dx * cs - dy * sn;
            let y = cy + dx * sn + dy * cs;
            acc = acc + sample_a(x, y);
        }
    }
    img_out[id.y * out_w() + id.x] = acc * weight;
}

/// Opacity (fades) and average: all channels × K.
@compute @workgroup_size(16, 16)
fn gain(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_a[i] * pf(K);
}

/// Sum of two frames (motion blur).
@compute @workgroup_size(16, 16)
fn add(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_a[i] + img_b[i];
}

/// Fills the output with a color (K..K+4).
@compute @workgroup_size(16, 16)
fn fill(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    img_out[id.y * out_w() + id.x] = p4(K);
}

/// Before / after: columns left of K come from `img_a`, the others from `img_b`.
@compute @workgroup_size(16, 16)
fn split(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    if (id.x < pu(K)) { img_out[i] = img_a[i]; } else { img_out[i] = img_b[i]; }
}

/// `render_video::composite`: layer `img_a` (opacity K, mode K+1) over the output, in place.
/// Modes: 0 source alpha, 1 add, 2 multiply, 3 screen.
@compute @workgroup_size(16, 16)
fn composite(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let mode = pu(K + 1u);
    let s = img_a[i] * pf(K);
    if (s.a <= 0.0 && mode != 1u) { return; }
    let d = img_out[i];
    var r: vec4<f32>;
    switch mode {
        case 1u: { r = vec4<f32>(d.rgb + s.rgb, d.a); }
        case 2u: { r = vec4<f32>(s.rgb * d.rgb + d.rgb * (1.0 - s.a), d.a); }
        case 3u: { r = vec4<f32>(s.rgb + d.rgb - s.rgb * d.rgb, d.a); }
        default: { r = over(s, d); }
    }
    img_out[i] = r;
}

// --- Transitions (`transition::Transition::apply`) -------------------------------------------
// K: kind, progress p, then the kind's settings (`Transition::kernel_params`, which computes
// everything that depends on the progress only).
// 0 crossfade; 1 through a color (K+2..K+6); 2 linear wipe (sine, cosine of the angle,
// softening, border); 3 iris (softening, cx, cy, reach, border); 4 clock (softening, cx, cy,
// full border, border in pixels); 6 zoom (zoom a, zoom b, mix, n, cx, cy; n zoom factors in T);
// 7 additive dissolve; 9 noise dissolve (cell, softening); 10 flash (gain, mix, color, lift);
// 11 opening from a center (shape, softening, cx, cy, rx, ry, borders u, v, diagonal, full);
// 13 blinds (vertical, count, softening, border); 14 checkerboard (cell, softening, border);
// 15 luma wipe (bright first, softening); 17 push, slide, whip pan (dx, dy, n, origin x, y of the
// output in the frame, what moves: 0 both, 1 b, 2 a; lay the still one under; n positions in T);
// 18 spin (zoom, mix, n, cx, cy; cos and sin in T, n for a then n for b); 19 glitch (step, band,
// block w, h, odds of a band, of a block, their shifts, split, b); 20 pixelate (block, mix);
// 21 ripple (amplitude, phase, waves, mix, cx, cy). Wipes with a border end with its
// premultiplied color (4 values). Motion blur continues in `smear` passes.

/// 32-bit integer hash (`transition::hash_u32`).
fn hash_u32(v: u32) -> u32 {
    var x = v;
    x = x ^ (x >> 16u);
    x = x * 0x7feb352du;
    x = x ^ (x >> 15u);
    x = x * 0x846ca68bu;
    return x ^ (x >> 16u);
}

fn cell_noise(cx: u32, cy: u32, salt: u32) -> u32 { return hash_u32(cx ^ hash_u32(cy ^ salt)); }

/// Position of a wipe's edge crossing a distance of 1 (`transition::edge_at`).
fn edge_at(p: f32, f: f32, bw: f32) -> f32 {
    return -(f + bw) / 2.0 + p * (1.0 + f + bw);
}

/// One pixel of a wipe with a border (`transition::wipe_pixel`): `s` is how far the edge has
/// gone past the pixel (> 0: b), `bw` the border thickness, `c` its premultiplied color.
fn wipe_pixel(i: u32, s: f32, f: f32, bw: f32, c: vec4<f32>) -> vec4<f32> {
    let a = img_a[i];
    if (bw <= 0.0) {
        let m = smooth01(clamp(s / f + 0.5, 0.0, 1.0));
        if (m > 0.0) { return lerp4(a, img_b[i], m); }
        return a;
    }
    let mb = smooth01(clamp((s - bw / 2.0) / f + 0.5, 0.0, 1.0));
    let ma = smooth01(clamp((-s - bw / 2.0) / f + 0.5, 0.0, 1.0));
    return a * ma + img_b[i] * mb + c * max(1.0 - ma - mb, 0.0);
}

/// Mask where each pixel switches when the progress passes its threshold `t`.
fn threshold_mask(p: f32, t: f32, f0: f32) -> f32 {
    let f = max(f0, 1e-4);
    return (p * (1.0 + f) - t) / f;
}

fn block_average_a(bx: u32, by: u32, block: u32) -> vec4<f32> {
    var acc = vec4<f32>(0.0);
    for (var j = 0u; j < 4u; j++) {
        for (var k = 0u; k < 4u; k++) {
            acc = acc + get_a_clamped(i32(bx + ((2u * k + 1u) * block) / 8u), i32(by + ((2u * j + 1u) * block) / 8u));
        }
    }
    return acc * 0.0625;
}

fn block_average_b(bx: u32, by: u32, block: u32) -> vec4<f32> {
    var acc = vec4<f32>(0.0);
    for (var j = 0u; j < 4u; j++) {
        for (var k = 0u; k < 4u; k++) {
            acc = acc + get_b_clamped(i32(bx + ((2u * k + 1u) * block) / 8u), i32(by + ((2u * j + 1u) * block) / 8u));
        }
    }
    return acc * 0.0625;
}

/// Index `i` folded into `0..n`: the outside of a frame is its mirror image, repeated
/// (`Frame::get_mirrored`).
fn mirror_index(i: i32, n: u32) -> u32 {
    let n2 = 2 * i32(n);
    var m = i % n2;
    if (m < 0) { m = m + n2; }
    if (m >= i32(n)) { m = n2 - 1 - m; }
    return u32(m);
}

fn get_a_mirror(x: i32, y: i32) -> vec4<f32> {
    return img_a[mirror_index(y, a_h()) * a_w() + mirror_index(x, a_w())];
}

fn get_b_mirror(x: i32, y: i32) -> vec4<f32> {
    return img_b[mirror_index(y, b_h()) * b_w() + mirror_index(x, b_w())];
}

/// Bilinear sampling with the mirror image outside the frame (`Frame::sample_mirror`).
fn sample_a_mirror(x: f32, y: f32) -> vec4<f32> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let tx = fx - x0;
    let ty = fy - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    let top = lerp4(get_a_mirror(ix, iy), get_a_mirror(ix + 1, iy), tx);
    let bottom = lerp4(get_a_mirror(ix, iy + 1), get_a_mirror(ix + 1, iy + 1), tx);
    return lerp4(top, bottom, ty);
}

fn sample_b_mirror(x: f32, y: f32) -> vec4<f32> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let tx = fx - x0;
    let ty = fy - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    let top = lerp4(get_b_mirror(ix, iy), get_b_mirror(ix + 1, iy), tx);
    let bottom = lerp4(get_b_mirror(ix, iy + 1), get_b_mirror(ix + 1, iy + 1), tx);
    return lerp4(top, bottom, ty);
}

/// Channel-split sample of a glitch: red and blue taken `split` pixels apart.
fn glitch_a(x: f32, y: f32, split: f32) -> vec4<f32> {
    let c = sample_a_mirror(x, y);
    return vec4<f32>(sample_a_mirror(x + split, y).r, c.g, sample_a_mirror(x - split, y).b, c.a);
}

fn glitch_b(x: f32, y: f32, split: f32) -> vec4<f32> {
    let c = sample_b_mirror(x, y);
    return vec4<f32>(sample_b_mirror(x + split, y).r, c.g, sample_b_mirror(x - split, y).b, c.a);
}

fn mask_mix(i: u32, m0: f32) -> vec4<f32> {
    let a = img_a[i];
    let m = smooth01(clamp(m0, 0.0, 1.0));
    if (m > 0.0) { return lerp4(a, img_b[i], m); }
    return a;
}

@compute @workgroup_size(16, 16)
fn transition(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let kind = pu(K);
    let p = clamp(pf(K + 1u), 0.0, 1.0);
    let wf = f32(out_w());
    let hf = f32(out_h());
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    var r: vec4<f32>;
    switch kind {
        case 1u: {
            let color = p4(K + 2u);
            if (p < 0.5) { r = lerp4(img_a[i], color, p * 2.0); } else { r = lerp4(color, img_b[i], p * 2.0 - 1.0); }
        }
        case 2u: {
            let sn = pf(K + 2u);
            let cs = pf(K + 3u);
            let aspect = wf / hf;
            let reach = 0.5 * (abs(cs) * aspect + abs(sn));
            let f = max(pf(K + 4u), 1e-4);
            let bw = pf(K + 5u);
            let edge = -reach - (f + bw) / 2.0 + p * (2.0 * reach + f + bw);
            let u = (x / wf - 0.5) * aspect;
            let v = y / hf - 0.5;
            r = wipe_pixel(i, edge - (u * cs + v * sn), f, bw, p4(K + 6u));
        }
        case 3u: {
            let f = max(pf(K + 2u), 1e-4);
            let cx = pf(K + 3u);
            let cy = pf(K + 4u);
            let bw = pf(K + 6u);
            let d = sqrt((x - cx) * (x - cx) + (y - cy) * (y - cy)) / pf(K + 5u);
            r = wipe_pixel(i, edge_at(p, f, bw) - d, f, bw, p4(K + 7u));
        }
        case 4u: {
            let f = max(pf(K + 2u), 1e-4);
            let cx = pf(K + 3u);
            let cy = pf(K + 4u);
            let full = pf(K + 5u);
            let t = atan2(x - cx, cy - y) / 6.2831855;
            let turn = t - floor(t);
            let rr = sqrt((x - cx) * (x - cx) + (y - cy) * (y - cy));
            let bw = min(pf(K + 6u) / (6.2831855 * max(rr, 1e-3)), full);
            r = wipe_pixel(i, edge_at(p, f, full) - turn, f, bw, p4(K + 7u));
        }
        case 6u: {
            let za = pf(K + 2u);
            let zb = pf(K + 3u);
            let m = pf(K + 4u);
            let n = max(pu(K + 5u), 1u);
            let cx = pf(K + 6u);
            let cy = pf(K + 7u);
            var ca = vec4<f32>(0.0);
            var cb = vec4<f32>(0.0);
            for (var k = 0u; k < n; k++) {
                let f = T[k];
                if (m < 1.0) {
                    let s = za * f;
                    ca = ca + sample_a(cx + (x - cx) / s, cy + (y - cy) / s);
                }
                if (m > 0.0) {
                    let s = zb * f;
                    cb = cb + sample_b(cx + (x - cx) / s, cy + (y - cy) / s);
                }
            }
            r = lerp4(ca * (1.0 / f32(n)), cb * (1.0 / f32(n)), m);
        }
        case 7u: {
            let ka = min(1.0, 2.0 * (1.0 - p));
            let kb = min(1.0, 2.0 * p);
            var c = img_a[i] * ka + img_b[i] * kb;
            c.a = min(c.a, 1.0);
            r = c;
        }
        case 9u: {
            let cell = max(pu(K + 2u), 1u);
            let t = f32(cell_noise(id.x / cell, id.y / cell, 0u) >> 8u) / 16777216.0;
            r = mask_mix(i, threshold_mask(p, t, pf(K + 3u)));
        }
        case 10u: {
            let gain = pf(K + 2u);
            let c = lerp4(img_a[i], img_b[i], pf(K + 3u));
            let tint = vec3<f32>(pf(K + 4u), pf(K + 5u), pf(K + 6u));
            let lift = pf(K + 7u) * c.a;
            r = vec4<f32>(c.rgb * (vec3<f32>(1.0) + gain * tint) + lift * tint, c.a);
        }
        case 11u: {
            let f = max(pf(K + 3u), 1e-4);
            let u = abs(x - pf(K + 4u)) / pf(K + 6u);
            let v = abs(y - pf(K + 5u)) / pf(K + 7u);
            let bu = pf(K + 8u);
            let bv = pf(K + 9u);
            var d: f32;
            var bw: f32;
            switch pu(K + 2u) {
                case 0u: { d = u; bw = bu; }
                case 1u: { d = v; bw = bv; }
                case 2u: { if (u >= v) { d = u; bw = bu; } else { d = v; bw = bv; } }
                case 3u: { d = (u + v) / 2.0; bw = pf(K + 10u); }
                default: { if (u <= v) { d = u; bw = bu; } else { d = v; bw = bv; } }
            }
            r = wipe_pixel(i, edge_at(p, f, pf(K + 11u)) - d, f, bw, p4(K + 12u));
        }
        case 13u: {
            let count = max(pu(K + 3u), 1u);
            let f = max(pf(K + 4u), 1e-4);
            let bw = pf(K + 5u);
            var c = id.y;
            var size = out_h();
            if (pu(K + 2u) == 1u) { c = id.x; size = out_w(); }
            let phase = f32(((2u * c + 1u) * count) % (2u * size)) / f32(2u * size);
            r = wipe_pixel(i, edge_at(p, f, bw) - phase, f, bw, p4(K + 6u));
        }
        case 14u: {
            let cell = max(pu(K + 2u), 1u);
            let f = max(pf(K + 3u), 1e-4);
            let bw = pf(K + 4u);
            let parity = f32(((id.x / cell) + (id.y / cell)) & 1u);
            let lp = clamp(p * 2.0 - parity, 0.0, 1.0);
            let u = (f32(id.x % cell) + 0.5) / f32(cell);
            r = wipe_pixel(i, edge_at(lp, f, bw) - u, f, bw, p4(K + 5u));
        }
        case 15u: {
            let l = clamp(luma709(straight(img_a[i])), 0.0, 1.0);
            var t = l;
            if (pu(K + 2u) == 1u) { t = 1.0 - l; }
            r = mask_mix(i, threshold_mask(p, t, pf(K + 3u)));
        }
        case 17u: {
            let dx = pf(K + 2u);
            let dy = pf(K + 3u);
            let n = max(pu(K + 4u), 1u);
            // The output can be larger than the frame (a margin for the smear passes).
            let fx = x + pf(K + 5u);
            let fy = y + pf(K + 6u);
            let moving = pu(K + 7u);
            var acc = vec4<f32>(0.0);
            for (var k = 0u; k < n; k++) {
                let e = T[k];
                if (moving == 2u) {
                    acc = acc + sample_a(fx - dx * e, fy - dy * e);
                } else {
                    let cb = sample_b(fx - dx * (e - 1.0), fy - dy * (e - 1.0));
                    if (moving == 1u) { acc = acc + cb; } else { acc = acc + (cb + sample_a(fx - dx * e, fy - dy * e)); }
                }
            }
            r = acc * (1.0 / f32(n));
            if (pu(K + 8u) == 1u) {
                if (moving == 1u) { r = over(r, img_a[i]); } else if (moving == 2u) { r = over(r, img_b[i]); }
            }
        }
        case 18u: {
            let scale = pf(K + 2u);
            let m = pf(K + 3u);
            let n = max(pu(K + 4u), 1u);
            let cx = pf(K + 5u);
            let cy = pf(K + 6u);
            let u = (x - cx) / scale;
            let v = (y - cy) / scale;
            var ca = vec4<f32>(0.0);
            var cb = vec4<f32>(0.0);
            for (var k = 0u; k < n; k++) {
                if (m < 1.0) {
                    let c = T[2u * k];
                    let s = T[2u * k + 1u];
                    ca = ca + sample_a_mirror(cx + u * c + v * s, cy - u * s + v * c);
                }
                if (m > 0.0) {
                    let c = T[2u * (n + k)];
                    let s = T[2u * (n + k) + 1u];
                    cb = cb + sample_b_mirror(cx + u * c + v * s, cy - u * s + v * c);
                }
            }
            r = lerp4(ca * (1.0 / f32(n)), cb * (1.0 / f32(n)), m);
        }
        case 19u: {
            let step = pu(K + 2u);
            let hr = cell_noise(id.y / max(pu(K + 3u), 1u), step, 0x5bd1e995u);
            let hb = cell_noise(id.x / max(pu(K + 4u), 1u), id.y / max(pu(K + 5u), 1u), step ^ 0x9e3779b9u);
            var shift = 0.0;
            if (f32(hr & 255u) < pf(K + 6u)) { shift = (f32((hr >> 8u) & 1023u) / 1023.0 - 0.5) * pf(K + 8u); }
            var split = pf(K + 10u);
            var swap = false;
            if (f32(hb & 255u) < pf(K + 7u)) {
                shift = shift + (f32((hb >> 8u) & 1023u) / 1023.0 - 0.5) * pf(K + 9u);
                split = split * 2.0;
                swap = ((hb >> 20u) & 3u) == 0u;
            }
            let from_b = (pu(K + 11u) == 1u) != swap;
            if (from_b) { r = glitch_b(x + shift, y, split); } else { r = glitch_a(x + shift, y, split); }
        }
        case 20u: {
            let block = max(pu(K + 2u), 1u);
            let m = pf(K + 3u);
            let bx = (id.x / block) * block;
            let by = (id.y / block) * block;
            var ca = vec4<f32>(0.0);
            var cb = vec4<f32>(0.0);
            if (m < 1.0) { ca = block_average_a(bx, by, block); }
            if (m > 0.0) { cb = block_average_b(bx, by, block); }
            r = lerp4(ca, cb, m);
        }
        case 21u: {
            let amp = pf(K + 2u);
            let phase = pf(K + 3u);
            let waves = pf(K + 4u);
            let u = x - pf(K + 6u);
            let v = y - pf(K + 7u);
            let d = sqrt(u * u + v * v);
            var sx = x;
            var sy = y;
            if (d > 1e-3) {
                let o = amp * sin(d / hf * waves * 6.2831855 - phase) / d;
                sx = x + u * o;
                sy = y + v * o;
            }
            r = lerp4(sample_a_mirror(sx, sy), sample_b_mirror(sx, sy), pf(K + 5u));
        }
        default: { r = lerp4(img_a[i], img_b[i], p); }
    }
    img_out[i] = r;
}

/// Motion blur of a transition, after its first pass (`transition::SmearPass`): the average of
/// n samples of `img_a`, each through an affine map of the pixel center.
/// K: n, mirror image outside `img_a` (1) or transparent, lay the result over `img_b` (1);
/// T: 6 values per sample (x' = T0·x + T1·y + T4, y' = T2·x + T3·y + T5).
@compute @workgroup_size(16, 16)
fn smear(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let n = max(pu(K), 1u);
    let mirror = pu(K + 1u) == 1u;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    var acc = vec4<f32>(0.0);
    for (var k = 0u; k < n; k++) {
        let j = 6u * k;
        let sx = T[j] * x + T[j + 1u] * y + T[j + 4u];
        let sy = T[j + 2u] * x + T[j + 3u] * y + T[j + 5u];
        if (mirror) { acc = acc + sample_a_mirror(sx, sy); } else { acc = acc + sample_a(sx, sy); }
    }
    var r = acc * (1.0 / f32(n));
    if (pu(K + 2u) == 1u) { r = over(r, img_b[i]); }
    img_out[i] = r;
}

// --- Video effects (`fx`) --------------------------------------------------------------------

/// Straight color c' = M·c + o (brightness and contrast, black and white, sepia, negative).
/// K..K+9: M row by row; K+9..K+12: o.
@compute @workgroup_size(16, 16)
fn fx_affine(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let r0 = p3(K);
    let r1 = p3(K + 3u);
    let r2 = p3(K + 6u);
    let o = p3(K + 9u);
    let d = vec3<f32>(r0.x * c.r + r0.y * c.g + r0.z * c.b, r1.x * c.r + r1.y * c.g + r1.z * c.b, r2.x * c.r + r2.y * c.g + r2.z * c.b) + o;
    img_out[i] = premul(d, p.a);
}

/// Color corrector. K: saturation, 1 / gamma, gain, offset, tint (3).
@compute @workgroup_size(16, 16)
fn fx_color_corrector(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let rgb = straight(p);
    let sat = pf(K);
    let inv_gamma = pf(K + 1u);
    let g = pf(K + 2u);
    let o = pf(K + 3u);
    let tint = p3(K + 4u);
    var c: vec3<f32>;
    for (var k = 0u; k < 3u; k++) {
        c[k] = fpow(max(rgb[k] * g * tint[k] + o, 0.0), inv_gamma);
    }
    let y = luma709(c);
    img_out[i] = premul(y + (c - y) * sat, p.a);
}

/// Chroma key. K: key (cb, cr), tolerance, softness.
@compute @workgroup_size(16, 16)
fn fx_chroma_key(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let y = luma709(c);
    let cb = (c.b - y) * 0.5389;
    let cr = (c.r - y) * 0.6350;
    let d = sqrt((cb - pf(K)) * (cb - pf(K)) + (cr - pf(K + 1u)) * (cr - pf(K + 1u)));
    img_out[i] = p * clamp((d - pf(K + 2u)) / pf(K + 3u), 0.0, 1.0);
}

/// Vignette. K: strength, radius, softness.
@compute @workgroup_size(16, 16)
fn fx_vignette(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let w = f32(out_w());
    let h = f32(out_h());
    let half_diag = sqrt(w * w + h * h) / 2.0;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let d = sqrt((x - w / 2.0) * (x - w / 2.0) + (y - h / 2.0) * (y - h / 2.0)) / half_diag;
    let soft = pf(K + 2u);
    let e = clamp((d - pf(K + 1u) + soft / 2.0) / soft, 0.0, 1.0);
    let k = 1.0 - pf(K) * e * e * (3.0 - 2.0 * e);
    let p = img_a[i];
    img_out[i] = vec4<f32>(p.rgb * k, p.a);
}

/// Gaussian blur, one direction (K: 0 horizontal, 1 vertical; K+1: radius); weights in `T`.
@compute @workgroup_size(16, 16)
fn fx_blur(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let vertical = pu(K) == 1u;
    let radius = i32(pu(K + 1u));
    var acc = vec4<f32>(0.0);
    for (var k = 0; k <= 2 * radius; k++) {
        let o = k - radius;
        var c: vec4<f32>;
        if (vertical) { c = get_a_clamped(i32(id.x), i32(id.y) + o); } else { c = get_a_clamped(i32(id.x) + o, i32(id.y)); }
        acc = acc + c * T[k];
    }
    img_out[id.y * out_w() + id.x] = acc;
}

/// Sharpen: a + (a − blur) × K, alpha of a.
@compute @workgroup_size(16, 16)
fn fx_sharpen(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let r = p + (p + img_b[i] * -1.0) * pf(K);
    img_out[i] = vec4<f32>(r.rgb, p.a);
}

/// Glow, 1: the highlights (threshold K), zero alpha.
@compute @workgroup_size(16, 16)
fn fx_glow_bright(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let c = img_a[i];
    let th = pf(K);
    img_out[i] = vec4<f32>(max(c.rgb - th * c.a, vec3<f32>(0.0)) / (1.0 - th), 0.0);
}

/// Glow, 2: a + halo × K (color only).
@compute @workgroup_size(16, 16)
fn fx_glow_add(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let h = img_b[i];
    img_out[i] = vec4<f32>(p.r + h.r * pf(K), p.g + h.g * pf(K), p.b + h.b * pf(K), p.a);
}

/// Pixelate, 1: the average of each block (output: one value per block; K: size).
@compute @workgroup_size(16, 16)
fn fx_pixelate_blocks(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let size = pu(K);
    let bx = id.x * size;
    let by = id.y * size;
    let x1 = min(bx + size, a_w());
    let y1 = min(by + size, a_h());
    var acc = vec4<f32>(0.0);
    for (var y = by; y < y1; y++) {
        for (var x = bx; x < x1; x++) {
            acc = acc + img_a[y * a_w() + x];
        }
    }
    img_out[id.y * out_w() + id.x] = acc * (1.0 / f32((x1 - bx) * (y1 - by)));
}

/// Pixelate, 2: each pixel takes the average of its block (`img_b`: the blocks, K: size).
@compute @workgroup_size(16, 16)
fn fx_pixelate_fill(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let size = pu(K);
    img_out[id.y * out_w() + id.x] = img_b[(id.y / size) * b_w() + id.x / size];
}

/// Shake: shifted and rotated resampling, extended edges. K: dx, dy, sin, cos.
@compute @workgroup_size(16, 16)
fn fx_shake(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let cx = f32(a_w()) / 2.0;
    let cy = f32(a_h()) / 2.0;
    let px = f32(id.x) + 0.5 - cx - pf(K);
    let py = f32(id.y) + 0.5 - cy - pf(K + 1u);
    let sn = pf(K + 2u);
    let cs = pf(K + 3u);
    let sx = cx + px * cs + py * sn;
    let sy = cy - px * sn + py * cs;
    img_out[id.y * out_w() + id.x] = sample_a(clamp(sx, 0.5, f32(a_w()) - 0.5), clamp(sy, 0.5, f32(a_h()) - 0.5));
}
