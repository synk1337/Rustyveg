// Open Flare (`flare.rs`): the light of a list of shapes, added in linear light. Compiled with the
// prelude and `kernels.wgsl` (noises, `smooth01`…).

const OF_STRIDE: u32 = 32u;
const OF_RAY: u32 = 7u;
const OF_PI: f32 = 3.14159265;
const OF_TAU: f32 = 6.28318531;

fn of_ramp(v: f32, lo: f32, hi: f32) -> f32 { return smooth01(clamp((v - lo) / max(hi - lo, 1e-5), 0.0, 1.0)); }

fn of_bump(u: f32, center: f32, width: f32) -> f32 {
    let t = (u - center) / width;
    return max(1.0 - t * t, 0.0);
}

/// The color of the rainbow at `u` (`flare::spectral`).
fn of_spectral(u: f32) -> vec3<f32> {
    return vec3<f32>(1.7 * of_bump(u, 0.82, 0.36) + 0.5 * of_bump(u, 0.02, 0.16), 1.45 * of_bump(u, 0.5, 0.31), 1.8 * of_bump(u, 0.18, 0.28));
}

/// The color of the shape at `o`: inner to outer at `t`, the rainbow's at `u` (`flare::color`).
fn of_color(o: u32, t: f32, u: f32) -> vec3<f32> {
    let c1 = vec3<f32>(T[o + 8u], T[o + 9u], T[o + 10u]);
    let c2 = vec3<f32>(T[o + 11u], T[o + 12u], T[o + 13u]);
    let c = c1 + (c2 - c1) * clamp(t, 0.0, 1.0);
    let s = T[o + 14u];
    if (s <= 0.0) { return c; }
    return c * (vec3<f32>(1.0) + (of_spectral(u) - vec3<f32>(1.0)) * s);
}

/// Noise around a circle of `count` cells (`flare::around`).
fn of_around(f: f32, count: f32, salt: u32) -> f32 {
    let i = floor(f);
    let a = f32(cell_noise(u32(i - count * floor(i / count)), 0u, salt) >> 8u) / 16777216.0;
    let j = i + 1.0;
    let b = f32(cell_noise(u32(j - count * floor(j / count)), 0u, salt) >> 8u) / 16777216.0;
    return a + (b - a) * smooth01(f - i);
}

fn of_angle(y: f32, x: f32) -> f32 {
    if (abs(x) + abs(y) < 1e-12) { return 0.0; }
    return atan2(y, x);
}

/// How far a point is in an iris, 1 on its outline (`flare::iris`).
fn of_iris(l: vec2<f32>, r: f32, blades: f32, roundness: f32) -> f32 {
    if (blades < 2.5 || r < 1e-5) { return r; }
    let step = OF_TAU / blades;
    let a = of_angle(l.y, l.x);
    let off = a - step * floor(a / step + 0.5);
    let flat_ = r * cos(off) / cos(step * 0.5);
    return flat_ + (r - flat_) * roundness;
}

/// The light of a sheet of ice crystals (`flare::crystals`).
fn of_crystals(x: f32, y: f32, salt: u32) -> f32 {
    let cx = floor(x);
    let cy = floor(y);
    var first = 9.0;
    var second = 9.0;
    // The nearest crystal: its number, and where it is. What it looks like is worked out after the
    // loop: within it, the compiler of DirectX 12 (FXC) gives another result.
    var hash = 0u;
    var near = vec2<f32>(0.0);
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            let gx = cx + f32(i);
            let gy = cy + f32(j);
            let h = cell_noise(u32(gx), u32(gy), salt);
            let d2 = vec2<f32>(gx + 0.1 + 0.8 * f32(h & 1023u) / 1023.0 - x, gy + 0.1 + 0.8 * f32((h >> 10u) & 1023u) / 1023.0 - y);
            let d = sqrt(d2.x * d2.x + d2.y * d2.y);
            if (d < first) {
                second = first;
                first = d;
                hash = h;
                near = d2;
            } else if (d < second) {
                second = d;
            }
        }
    }
    let facet = f32(hash >> 20u) / 4095.0;
    let tilt = near.x * (f32(hash & 1023u) / 1023.0 - 0.5) + near.y * (f32((hash >> 10u) & 1023u) / 1023.0 - 0.5);
    let edge = 1.0 - of_ramp(second - first, 0.0, 0.09);
    let lit = max(0.6 + 1.6 * tilt, 0.0);
    return 0.45 * facet * facet * lit + 0.8 * edge * edge * (0.25 + 0.75 * facet);
}

fn of_rays(o: u32, l: vec2<f32>, r: f32) -> vec3<f32> {
    let count = u32(T[o + 25u]);
    if (r >= 1.0 || count == 0u) { return vec3<f32>(0.0); }
    let first = u32(T[o + 24u]);
    let n = f32(count);
    let f = of_angle(l.y, l.x) / OF_TAU * n;
    let near = floor(f + 0.5);
    var sum = vec3<f32>(0.0);
    let beside = select(1.0, 0.0, n < 2.5);
    for (var d = -beside; d <= 1.0; d += 1.0) {
        let i = near + d;
        let q0 = first + min(u32(i - n * floor(i / n)), count - 1u) * OF_RAY;
        let len = T[q0 + 3u];
        let start = T[q0 + 6u];
        let along = l.x * T[q0 + 1u] + l.y * T[q0 + 2u];
        if (along <= start || along >= len) { continue; }
        let u = (along - start) / (len - start);
        let needle = 1.0 - u;
        let petal = 2.6 * sqrt(u) * (1.0 - u);
        let wide = T[q0 + 4u] * (needle + (petal - needle) * T[o + 15u]);
        let w = max(wide, T[o + 16u]);
        let v = (l.y * T[q0 + 1u] - l.x * T[q0 + 2u]) / w;
        let q = 1.0 - v * v;
        if (q <= 0.0) { continue; }
        var apart = 1.0;
        if (n >= 3.5) { apart = 1.0 - smooth01(clamp((abs(f - i - T[q0]) - 0.5) / 0.5, 0.0, 1.0)); }
        var born = 1.0;
        if (T[o + 18u] > 0.0) { born = smooth01(min(u / T[o + 18u], 1.0)); }
        let k = born * q * q * (wide / w) * exp2(T[o + 17u] * log2(max(1.0 - u, 1e-6))) * T[q0 + 5u] * apart;
        sum += of_color(o, along, u) * k;
    }
    return sum;
}

/// A light and how its flare shows (`flare::Light`).
struct OfLight { shift: vec2<f32>, scale: f32, away: f32, color: vec3<f32>, turn: vec2<f32> }

/// A pixel of a picture laid in the light (`flare_matter::unpack`).
fn of_texel(at: u32, w: i32, h: i32, x: i32, y: i32) -> vec3<f32> {
    let u = u32(T[at + u32(clamp(y, 0, h - 1) * w + clamp(x, 0, w - 1))]);
    let v = vec3<f32>(f32(u & 255u), f32((u >> 8u) & 255u), f32((u >> 16u) & 255u)) / 255.0;
    return v * v * v * v;
}

fn of_texture(o: u32, u: f32, v: f32) -> vec3<f32> {
    let at = u32(T[o + 15u]);
    let w = i32(T[o + 16u]);
    let h = i32(T[o + 17u]);
    let x = u * f32(w) - 0.5;
    let y = v * f32(h) - 0.5;
    let x0 = floor(x);
    let y0 = floor(y);
    let i = i32(x0);
    let j = i32(y0);
    let top = lerp3(of_texel(at, w, h, i, j), of_texel(at, w, h, i + 1, j), x - x0);
    let low = lerp3(of_texel(at, w, h, i, j + 1), of_texel(at, w, h, i + 1, j + 1), x - x0);
    return top * (1.0 - (y - y0)) + low * (y - y0);
}

/// What the form of the shape at `o` of the table brings for the light `at` (`flare::shape_light`).
fn of_shape(o: u32, x: f32, y: f32, at: OfLight) -> vec3<f32> {
    var dx = x - T[o + 1u];
    var dy = y - T[o + 2u];
    if (T[o + 28u] < 0.5) {
        dx = (dx - at.shift.x * T[o + 7u]) / at.scale;
        dy = (dy - at.shift.y * T[o + 7u]) / at.scale;
        if (T[o + 31u] > 0.5) {
            let tx = dx * at.turn.x + dy * at.turn.y;
            dy = dy * at.turn.x - dx * at.turn.y;
            dx = tx;
        }
    }
    let l = vec2<f32>(T[o + 3u] * dx + T[o + 4u] * dy, T[o + 5u] * dx + T[o + 6u] * dy);
    let r = sqrt(l.x * l.x + l.y * l.y);
    let p0 = T[o + 15u];
    let p1 = T[o + 16u];
    let p2 = T[o + 17u];
    let p3_ = T[o + 18u];
    let p4_ = T[o + 19u];
    let none = vec3<f32>(0.0);
    let form = u32(T[o]);
    if (form == 0u) {
        if (r >= 1.0) { return none; }
        let k = 1.0 - r * r;
        let e = p0 * p0;
        return of_color(o, sqrt(r), r) * (k * k * e / (r * r + e));
    }
    if (form == 1u) { return of_rays(o, l, r); }
    if (form == 2u) {
        let ax = abs(l.x);
        if (ax >= 1.0) { return none; }
        let v = l.y / (1.0 - 0.8 * ax * ax);
        let q = 1.0 - v * v;
        if (q <= 0.0) { return none; }
        let q4 = q * q * q * q;
        let along = (1.0 - ax) * (1.0 - ax) * (0.12 / (0.12 + ax) * 0.6 + 0.4);
        return of_color(o, ax * 1.6, ax) * (along * (q4 * q4 * q4 + 0.6 * p0 * q * q * q));
    }
    if (form == 3u) {
        let q = of_iris(l, r, p0, p1);
        let fringe = T[o + 20u];
        if (q >= 1.0 + fringe) { return none; }
        let qc = vec3<f32>(q / (1.0 + fringe), q, q / max(1.0 - fringe, 1e-3));
        let body = vec3<f32>(1.0) - vec3<f32>(of_ramp(qc.x, 1.0 - p2, 1.0), of_ramp(qc.y, 1.0 - p2, 1.0), of_ramp(qc.z, 1.0 - p2, 1.0));
        var fill = vec3<f32>(1.0) + p4_ * qc * qc;
        if (p4_ >= 0.0) { fill = vec3<f32>(1.0 - p4_) + p4_ * qc * qc; }
        let rim_w = T[o + 22u];
        let t = (qc - vec3<f32>(1.0 - p2 * 0.5 - rim_w)) / rim_w;
        let rim = max(vec3<f32>(1.0) - t * t, vec3<f32>(0.0));
        let lit = (body * fill * T[o + 21u] + rim * rim * p3_) * (1.0 + T[o + 23u] * clamp(l.x, -1.0, 1.0));
        return of_color(o, q * q, 0.5 + 0.5 * l.x) * select(lit, none, qc >= vec3<f32>(1.0));
    }
    if (form == 4u) {
        let t = (r - (1.0 - p0)) / p0;
        let q = 1.0 - t * t;
        if (q <= 0.0) { return none; }
        let a = of_angle(l.y, l.x);
        var k = q * q;
        if (p1 < OF_PI) { k *= 1.0 - of_ramp(abs(a), p1 - p2, p1 + 1e-3); }
        if (p3_ > 0.0 && k > 0.0) {
            let f = (a / OF_TAU + 0.5) * p4_;
            let salt = u32(T[o + 20u]);
            let n = of_around(f, p4_, salt) * (0.4 + 0.6 * of_around(f * 3.0, p4_ * 3.0, salt + 1u));
            k *= 1.0 + (3.2 * n * n - 1.0) * p3_;
        }
        return of_color(o, 0.5 + 0.5 * t, 0.5 + 0.5 * t) * k;
    }
    if (form == 5u) {
        if (r >= 1.0 + p4_) { return none; }
        var side = 0.5;
        if (r > 1e-5) { side = 0.5 + 0.5 * l.x / r; }
        let lit = exp2(p1 * log2(max(side, 1e-6)));
        let q = vec3<f32>(r / (1.0 + p4_), r, r / max(1.0 - p4_, 1e-3));
        let body = vec3<f32>(1.0) - vec3<f32>(of_ramp(q.x, 0.94, 1.0), of_ramp(q.y, 0.94, 1.0), of_ramp(q.z, 0.94, 1.0));
        let k = body * (exp2(p0 * log2(max(q, vec3<f32>(1e-6)))) * lit + vec3<f32>(p2));
        return of_color(o, r, r) * select(k, none, q >= vec3<f32>(1.0));
    }
    if (form == 6u) {
        if (r >= 1.0) { return none; }
        let p = l * p0 + vec2<f32>(64.0);
        let salt = u32(p4_);
        let a = fbm(p.x + p2, p.y + 0.6 * p2, salt);
        let b = fbm(p.x * 1.3 - 0.8 * p2 + 3400.0, p.y * 1.3 + 0.5 * p2 + 31.0, salt + 7u);
        let n = 1.0 - abs(a - b) * 2.2;
        let k = 1.0 - r;
        let v = k * k * (p3_ / (r + p3_)) * (1.0 - p1 + p1 * 2.2 * fpow(max(n, 0.0), 3.0 + 9.0 * p1));
        return of_color(o, r * 1.3, r) * v;
    }
    if (form == 8u) {
        let side = max(abs(l.x), abs(l.y));
        if (side >= 1.0) { return none; }
        let v = of_texture(o, l.x * 0.5 + 0.5, l.y * 0.5 + 0.5);
        let grey = (v.r + v.g + v.b) / 3.0;
        var k = 1.0;
        if (p4_ > 0.0) { k = 1.0 - of_ramp(side, 1.0 - p4_, 1.0); }
        return of_color(o, r, r) * (vec3<f32>(grey) + (v - vec3<f32>(grey)) * p3_) * k;
    }
    if (r >= 1.0) { return none; }
    let px = x * p0 + 40.0;
    let py = y * p0 + 40.0;
    let salt = u32(p4_);
    var n = 0.0;
    if (p1 < 0.5) {
        let v = fbm(px * 0.7, py * 2.2 + 0.8 * fbm(px * 0.5, py * 0.5, salt + 3u), salt);
        n = of_ramp(v, 1.0 - p2 - 0.12, 1.0 - p2 + 0.35);
    } else {
        let grown = of_ramp(fbm(px * 0.45, py * 0.45, salt + 3u), 0.75 - 0.75 * p2, 1.05 - 0.55 * p2);
        let large = of_crystals(px, py, salt);
        n = grown * (0.65 * large + 0.55 * of_crystals(px * 2.7 + 9.0, py * 2.7 + 4.0, salt + 5u) * (0.4 + large));
    }
    let k = 1.0 - r;
    return of_color(o, r, r) * (n * k * k);
}

fn of_encode(c: vec3<f32>) -> vec3<f32> { return vec3<f32>(display_encode(c.r), display_encode(c.g), display_encode(c.b)); }
fn of_decode(c: vec3<f32>) -> vec3<f32> { return vec3<f32>(display_decode(c.r), display_decode(c.g), display_decode(c.b)); }

/// The light `l` laid on the pixel `p` (`flare::laid`).
fn of_laid(p: vec4<f32>, light: vec3<f32>, blend: u32) -> vec4<f32> {
    var s = p;
    if (blend == 3u) { s = vec4<f32>(0.0); }
    let l = max(light, vec3<f32>(0.0));
    var c: vec3<f32>;
    var k: vec3<f32>;
    if (blend == 1u) {
        let v = of_decode(s.rgb);
        c = of_encode(min(v + l, max(v, vec3<f32>(1.0))));
        k = of_encode(min(l, vec3<f32>(1.0)));
    } else if (blend == 2u) {
        k = of_encode(min(l, vec3<f32>(1.0)));
        c = s.rgb + k * max(vec3<f32>(1.0) - s.rgb, vec3<f32>(0.0));
    } else {
        let q = vec3<f32>(1.0) - exp(-l);
        let v = of_decode(s.rgb);
        c = of_encode(v + q * max(vec3<f32>(1.0) - v, vec3<f32>(0.0)));
        k = of_encode(q);
    }
    return vec4<f32>(c, s.a + max(max(k.r, k.g), k.b) * max(1.0 - s.a, 0.0));
}

// ---------------------------------------------------------------------------------------------
// The lights of the picture (`flare::Sense`). K: the light of the settings (pixels), the zone, the
// threshold, its softness, how much a light stands out, what is read (1 the light, 2 the
// transparency), onto the light (1), how much its size counts, how much of its color, how many, the
// center of the lens, the size of the picture, how much brighter at its edges, how wide those are, the
// radius from which a light counts whole.

const OF_CELLS: i32 = 64;
const OF_AROUND: f32 = 1.6;
const OF_USUAL: f32 = 0.02;

fn of_moves() -> bool { return pf(K + 7u) > 0.5 || pf(K + 10u) > 1.5; }

fn of_half() -> f32 { return pf(K + 2u) * select(OF_AROUND, 1.0, pf(K + 10u) > 1.5); }

fn of_bright(c: vec3<f32>) -> f32 { return 0.4 * luma709(c) + 0.6 * max(max(c.r, c.g), c.b); }

/// The square around the light, cell by cell (`flare::cells`), two pixels for each: how much light,
/// where, how bright on the whole; its color, the area lit.
@compute @workgroup_size(16, 16)
fn fx_flare_cells(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= u32(OF_CELLS) || id.y >= u32(OF_CELLS)) { return; }
    let at0 = vec2<f32>(pf(K), pf(K + 1u));
    let lo = pf(K + 3u) - pf(K + 4u);
    let hi = pf(K + 3u) + pf(K + 4u);
    let half_ = of_half();
    let cell = 2.0 * half_ / f32(OF_CELLS);
    let n = clamp(ceil(cell), 1.0, 24.0);
    var points = 0.0;
    var lit = 0.0;
    var at = vec2<f32>(0.0);
    var mean = 0.0;
    var color = vec3<f32>(0.0);
    var area = 0.0;
    for (var j = 0; j < i32(n); j++) {
        for (var i = 0; i < i32(n); i++) {
            let d = (vec2<f32>(f32(id.x), f32(id.y)) + (vec2<f32>(f32(i), f32(j)) + 0.5) / n) * cell - half_;
            let q = floor(at0 + d);
            if (q.x < 0.0 || q.y < 0.0 || q.x >= f32(a_w()) || q.y >= f32(a_h())) { continue; }
            let px = img_a[u32(q.y) * a_w() + u32(q.x)];
            let b = of_bright(px.rgb);
            var seen = 1.0 - px.a;
            if (pf(K + 6u) < 1.5) { seen = of_ramp(b, lo, hi); }
            let pull = seen * seen * (0.02 + b * b * b * b);
            points += 1.0;
            lit += pull;
            at += pull * d;
            mean += b;
            color += pull * px.rgb;
            area += seen;
        }
    }
    if (points > 0.0) { mean = mean / points; } else { mean = -1.0; }
    let i = id.y * out_w() + 2u * id.x;
    img_out[i] = vec4<f32>(lit, at, mean);
    img_out[i + 1u] = vec4<f32>(color, area * cell * cell / (n * n));
}

fn of_stands(lit: f32, around: f32) -> f32 {
    let c = pf(K + 5u);
    if (c <= 0.0) { return 1.0; }
    return of_ramp(lit - around, 0.5 * c, 1.5 * c);
}

/// The light found `shift` away from that of the settings (`flare::found`).
fn of_found(shift: vec2<f32>, gain_: f32, area: f32, color: vec3<f32>) -> OfLight {
    let from_ = vec2<f32>(pf(K), pf(K + 1u));
    let lens = vec2<f32>(pf(K + 11u), pf(K + 12u));
    let w = pf(K + 13u);
    let h = pf(K + 14u);
    let at = from_ + shift;
    var out: OfLight;
    out.shift = shift;
    out.scale = 1.0;
    out.turn = vec2<f32>(1.0, 0.0);
    var gain = gain_;
    if (of_moves()) {
        let size = clamp(sqrt(sqrt(area / OF_PI) / (h * OF_USUAL)), 0.4, 1.5);
        let inside = min(min(at.x, w - at.x), min(at.y, h - at.y)) / h;
        let boost = pf(K + 15u) * (1.0 - of_ramp(inside, 0.0, pf(K + 16u)));
        out.scale = exp2(log2(size) * pf(K + 8u)) * (1.0 + 0.3 * boost);
        gain *= 1.0 + boost;
    }
    let a = lens - from_;
    let b = lens - at;
    let la = sqrt(a.x * a.x + a.y * a.y);
    let lb = sqrt(b.x * b.x + b.y * b.y);
    out.away = min(lb / (0.75 * h), 1.0);
    if (la > 1e-3 && lb > 1e-3) { out.turn = vec2<f32>(a.x * b.x + a.y * b.y, a.x * b.y - a.y * b.x) / (la * lb); }
    let top = max(max(max(color.r, color.g), color.b), 1e-4);
    out.color = (vec3<f32>(1.0) + (of_decode(clamp(color / top, vec3<f32>(0.0), vec3<f32>(1.0))) - vec3<f32>(1.0)) * pf(K + 9u)) * gain;
    return out;
}

/// Three pixels for a light.
fn of_keep(at: u32, l: OfLight) {
    img_out[at] = vec4<f32>(l.shift, l.scale, l.away);
    img_out[at + 1u] = vec4<f32>(l.color, l.turn.x);
    img_out[at + 2u] = vec4<f32>(l.turn.y, 0.0, 0.0, 0.0);
}

fn of_middle(x: i32, y: i32) -> vec2<f32> { return (vec2<f32>(f32(x), f32(y)) + 0.5) / f32(OF_CELLS) * 2.0 - 1.0; }

/// The light of the zone, all of it as one, in three pixels (`flare::one`). A: the cells.
@compute @workgroup_size(16, 16)
fn fx_flare_one(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x != 0u || id.y != 0u) { return; }
    var weight = 0.0;
    var lit = 0.0;
    var area = 0.0;
    var sum = 0.0;
    var at = vec2<f32>(0.0);
    var color = vec3<f32>(0.0);
    var ring = 0.0;
    var ring_cells = 0.0;
    for (var i = 0; i < OF_CELLS * OF_CELLS; i++) {
        let q = of_middle(i % OF_CELLS, i / OF_CELLS);
        let d = (q.x * q.x + q.y * q.y) * OF_AROUND * OF_AROUND;
        if (d < 1.0) {
            let k = 1.0 - d;
            let c = img_a[2 * i];
            let e = img_a[2 * i + 1];
            weight += k;
            lit += k * e.w;
            area += e.w;
            sum += k * c.x;
            at += k * c.yz;
            color += k * e.rgb;
        } else if (d > 1.3) {
            let mean = img_a[2 * i].w;
            if (mean >= 0.0) {
                ring += mean;
                ring_cells += 1.0;
            }
        }
    }
    let cell = 2.0 * of_half() / f32(OF_CELLS);
    let room = weight * cell * cell;
    let mode = pu(K + 6u);
    let h = pf(K + 14u);
    var gain = 1.0;
    var shift = vec2<f32>(0.0);
    if (mode == 2u) { gain = lit / room; }
    if (sum <= 1e-6) {
        if (mode == 1u) { gain = 0.0; }
        area = OF_PI * (h * OF_USUAL) * (h * OF_USUAL);
        color = vec3<f32>(1.0);
    } else {
        color = color / sum;
        if (mode == 1u) {
            var apart = 1.0;
            if (ring_cells > 0.0) { apart = of_stands(of_bright(color), ring / ring_cells); }
            let whole = 1.5 * pf(K + 17u);
            gain = min(lit / min(room / 12.0, OF_PI * whole * whole), 1.0) * apart;
        }
        if (pf(K + 7u) > 0.5) { shift = at / sum; }
    }
    of_keep(0u, of_found(shift, gain, area, color));
}

fn of_lit(x: i32, y: i32) -> f32 {
    if (x < 0 || y < 0 || x >= OF_CELLS || y >= OF_CELLS) { return 0.0; }
    return img_a[2 * (y * OF_CELLS + x)].x;
}

fn of_near(x: i32, y: i32) -> f32 {
    return 0.25 * of_lit(x - 1, y - 1) + 0.5 * of_lit(x, y - 1) + 0.25 * of_lit(x + 1, y - 1)
        + 0.5 * of_lit(x - 1, y) + of_lit(x, y) + 0.5 * of_lit(x + 1, y)
        + 0.25 * of_lit(x - 1, y + 1) + 0.5 * of_lit(x, y + 1) + 0.25 * of_lit(x + 1, y + 1);
}

/// The light centered on each cell, if there is one (`flare::peak`), in two pixels: how strong it is
/// among the others (0: none), where it is, how much it shows; its color, its area. A: the cells.
@compute @workgroup_size(16, 16)
fn fx_flare_peaks(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= u32(OF_CELLS) || id.y >= u32(OF_CELLS)) { return; }
    let i = id.y * out_w() + 2u * id.x;
    img_out[i] = vec4<f32>(0.0);
    img_out[i + 1u] = vec4<f32>(0.0);
    let x = i32(id.x);
    let y = i32(id.y);
    let q = of_middle(x, y);
    let d = sqrt(q.x * q.x + q.y * q.y);
    if (d >= 1.0) { return; }
    let here = of_near(x, y);
    if (here <= 1e-6) { return; }
    for (var b = -2; b <= 2; b++) {
        for (var a = -2; a <= 2; a++) {
            if (a == 0 && b == 0) { continue; }
            let other = of_near(x + a, y + b);
            if (other > here || ((b < 0 || (b == 0 && a < 0)) && other == here)) { return; }
        }
    }
    var sum = 0.0;
    var at = vec2<f32>(0.0);
    var color = vec3<f32>(0.0);
    var area = 0.0;
    var ring = 0.0;
    var ring_cells = 0.0;
    for (var b = -4; b <= 4; b++) {
        for (var a = -4; a <= 4; a++) {
            let cx = x + a;
            let cy = y + b;
            if (cx < 0 || cy < 0 || cx >= OF_CELLS || cy >= OF_CELLS) { continue; }
            let far = max(abs(a), abs(b));
            if (far == 2) { continue; }
            let c = img_a[2 * (cy * OF_CELLS + cx)];
            if (far <= 1) {
                let e = img_a[2 * (cy * OF_CELLS + cx) + 1];
                sum += c.x;
                at += c.yz;
                color += e.rgb;
                area += e.w;
            } else if (c.w >= 0.0) {
                ring += c.w;
                ring_cells += 1.0;
            }
        }
    }
    color = color / sum;
    let lit = of_bright(color);
    var apart = 1.0;
    if (ring_cells > 0.0) { apart = of_stands(lit, ring / ring_cells); }
    let h = pf(K + 14u);
    let gain = min(area / (OF_PI * pf(K + 17u) * pf(K + 17u)), 1.0) * apart * (1.0 - of_ramp(d, 0.85, 1.0));
    let score = gain * lit * (0.2 + min(sqrt(area / OF_PI) / (OF_USUAL * h), 2.0));
    if (score <= 1e-4) { return; }
    img_out[i] = vec4<f32>(score, at / sum, gain);
    img_out[i + 1u] = vec4<f32>(color, area);
}

/// What the search below goes through: the score of each light, where it is, how much it shows; the
/// pixel that holds it.
var<private> of_peaks: array<vec4<f32>, 512>;
var<private> of_places: array<u32, 512>;

/// The strongest lights, the first one first, three pixels each (`flare::several`). A: the peaks.
@compute @workgroup_size(16, 16)
fn fx_flare_several(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x != 0u || id.y != 0u) { return; }
    let count = pu(K + 10u);
    let cell = 2.0 * of_half() / f32(OF_CELLS);
    var n = 0u;
    for (var i = 0u; i < u32(OF_CELLS * OF_CELLS); i++) {
        let c = img_a[2u * i];
        if (c.x <= 0.0 || n >= 512u) { continue; }
        of_peaks[n] = c;
        of_places[n] = i;
        n++;
    }
    for (var k = 0u; k < count; k++) {
        var best = 0u;
        var score = 0.0;
        for (var i = 0u; i < n; i++) {
            if (of_peaks[i].x > score) {
                score = of_peaks[i].x;
                best = i;
            }
        }
        if (score <= 1e-4) {
            var none: OfLight;
            none.scale = 1.0;
            none.turn = vec2<f32>(1.0, 0.0);
            of_keep(3u * k, none);
            continue;
        }
        let c = of_peaks[best];
        let e = img_a[2u * of_places[best] + 1u];
        // What is left of the others near it (`flare::left`).
        let part = min(e.w / (9.0 * cell * cell), 1.0);
        let filled = part * part;
        for (var i = 0u; i < n; i++) {
            let p = of_peaks[i];
            let d = p.yz - c.yz;
            let left = of_ramp(sqrt(d.x * d.x + d.y * d.y) / cell, 2.0 + 4.0 * filled, 3.0 + 6.0 * filled);
            of_peaks[i] = vec4<f32>(p.x * left, p.yz, p.w * left);
        }
        of_keep(3u * k, of_found(c.yz, c.w, e.w, e.rgb));
    }
}

/// Which shapes reach each tile, for each light: a bit for each, 24 in a number. The last line holds
/// the lights again. K: as `fx_open_flare`. A: the lights. T: the shapes.
@compute @workgroup_size(16, 16)
fn fx_flare_bins(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let out = id.y * out_w() + id.x;
    if (id.y + 1u == out_h()) {
        if (id.x < a_w()) { img_out[out] = img_a[id.x]; } else { img_out[out] = vec4<f32>(0.0); }
        return;
    }
    let side = pf(K);
    let wide = pu(K + 19u);
    let shapes = pu(K + 17u);
    let total = shapes * pu(K + 18u);
    let lo = vec2<f32>(f32(id.x / wide), f32(id.y)) * side - 1.0;
    let hi = lo + side + 2.0;
    var words = vec4<f32>(0.0);
    if (id.x < pu(K + 1u) * wide) {
        let first = (id.x % wide) * 96u;
        for (var b = 0u; b < 96u; b++) {
            let name = first + b;
            if (name >= total) { break; }
            let k = name / shapes;
            let o = (name % shapes) * OF_STRIDE;
            let l0 = img_a[3u * k];
            let l1 = img_a[3u * k + 1u];
            var at = vec2<f32>(T[o + 1u], T[o + 2u]);
            var reach = vec2<f32>(T[o + 29u], T[o + 30u]);
            if (T[o + 28u] < 0.5) {
                if (max(max(l1.r, l1.g), l1.b) <= 1e-4) { continue; }
                at += l0.xy * T[o + 7u];
                if (T[o + 31u] > 0.5) { reach = vec2<f32>(max(reach.x, reach.y) * 1.4142136); }
                reach *= l0.z;
            } else if (k > 0u) { continue; }
            if (at.x + reach.x < lo.x || at.x - reach.x > hi.x || at.y + reach.y < lo.y || at.y - reach.y > hi.y) { continue; }
            words[b / 24u] += f32(1u << (b % 24u));
        }
    }
    img_out[out] = words;
}

/// Light `k` as found in the picture (`B`), or that of the settings.
fn of_light(k: u32) -> OfLight {
    var l: OfLight;
    if (pu(K + 5u) == 0u) {
        let q = K + 6u;
        l.shift = vec2<f32>(pf(q), pf(q + 1u));
        l.scale = pf(q + 2u);
        l.away = pf(q + 3u);
        l.color = p3(q + 4u);
        l.turn = vec2<f32>(pf(q + 7u), pf(q + 8u));
        return l;
    }
    let at = pu(K + 20u) * b_w() + 3u * k;
    let a = img_b[at];
    let b = img_b[at + 1u];
    l.shift = a.xy;
    l.scale = a.z;
    l.away = a.w;
    l.color = b.rgb;
    l.turn = vec2<f32>(b.w, img_b[at + 2u].x);
    return l;
}

/// `flare::there`.
fn of_there(shown: f32, away: f32) -> f32 {
    let c = smooth01(away);
    if (shown >= 0.0) { return 1.0 - shown + shown * c; }
    return 1.0 + shown - shown * (1.0 - c);
}

/// How much the light `l` reveals the mark at `o` (`flare::reveal`).
fn of_reveal(o: u32, l: OfLight, x: f32, y: f32) -> f32 {
    let mark = of_mark(o);
    var c = vec2<f32>(T[o + 1u], T[o + 2u]);
    if (mark == 3u) { c = vec2<f32>(x, y); }
    let d2 = c - vec2<f32>(pf(K + 15u), pf(K + 16u)) - l.shift;
    let d = sqrt(d2.x * d2.x + d2.y * d2.y);
    let far = d / max(T[o + 27u] * l.scale, 1.0);
    var k = max(1.0 - far * far, 0.0);
    k *= k;
    if (mark == 2u) {
        let m = vec2<f32>(T[o + 3u], T[o + 4u]);
        let across = abs(m.x * d2.y - m.y * d2.x) / (max(sqrt(m.x * m.x + m.y * m.y), 1e-9) * max(d, 1e-3));
        k *= across * across * across * across;
    }
    return k;
}

fn of_mark(o: u32) -> u32 { return u32(T[o + 28u]); }

/// The light that the shape at `o` brings for the light `l`, or for a mark of the lens for all of
/// them (`flare::lit`).
fn of_brings(o: u32, l: OfLight, x: f32, y: f32) -> vec3<f32> {
    let c = of_shape(o, x, y, l);
    if (max(max(c.r, c.g), c.b) <= 0.0) { return vec3<f32>(0.0); }
    let shown = T[o + 26u];
    if (T[o + 28u] < 0.5) { return c * l.color * of_there(shown, l.away); }
    var sum = vec3<f32>(0.0);
    for (var k = 0u; k < pu(K + 18u); k++) {
        let other = of_light(k);
        sum += other.color * (of_there(shown, other.away) * of_reveal(o, other, x, y));
    }
    return c * sum;
}

/// The flare (`flare::draw`). K: the side of the tiles (pixels), how many across, where the starts
/// of their lists are in T, where the lists are, the blending, whether the light is that of the
/// settings (0), the one found (1) or several (2: the lists are in `img_b`); the light of the settings
/// (nine values) and where it is; how many shapes, how many lights, the pixels of a list of
/// `fx_flare_bins`, and on which line of `img_b` the lights are. T: the shapes, their rays, the
/// pictures they lay, the starts, the lists.
@compute @workgroup_size(16, 16)
fn fx_open_flare(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let side = pu(K);
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    var l = vec3<f32>(0.0);
    if (pu(K + 5u) == 2u) {
        let shapes = pu(K + 17u);
        let wide = pu(K + 19u);
        let first = (id.y / side) * b_w() + (id.x / side) * wide;
        // The light read last: the shapes of one come one after the other.
        var known = 9999u;
        var at: OfLight;
        for (var j = 0u; j < wide * 4u; j++) {
            var bits = u32(img_b[first + j / 4u][j % 4u]);
            while (bits != 0u) {
                let name = j * 24u + firstTrailingBit(bits);
                bits &= bits - 1u;
                let k = name / shapes;
                if (k != known) {
                    at = of_light(k);
                    known = k;
                }
                l += of_brings((name % shapes) * OF_STRIDE, at, x, y);
            }
        }
    } else {
        let at = of_light(0u);
        let tile = pu(K + 2u) + (id.y / side) * pu(K + 1u) + id.x / side;
        let lists = pu(K + 3u);
        let from_ = u32(T[tile]);
        let to_ = u32(T[tile + 1u]);
        for (var j = from_; j < to_; j++) {
            l += of_brings(u32(T[lists + j]) * OF_STRIDE, at, x, y);
        }
    }
    img_out[i] = of_laid(img_a[i], l, pu(K + 4u));
}
