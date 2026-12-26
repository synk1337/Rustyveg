// Open Flare (`flare.rs`): the light of a list of shapes, added in linear light. Compiled with the
// prelude and `kernels.wgsl` (noises, `smooth01`…).

const OF_STRIDE: u32 = 26u;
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

/// The light of the shape at `o` of the table (`flare::shape_light`).
fn of_shape(o: u32, x: f32, y: f32, shift: vec2<f32>) -> vec3<f32> {
    let dx = x - T[o + 1u] - shift.x * T[o + 7u];
    let dy = y - T[o + 2u] - shift.y * T[o + 7u];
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

/// What the flare reads in the picture (`flare::sense`), in two pixels: how much of the light
/// shows and where it is; its color. K: the light (pixels), the zone, the threshold, its softness,
/// what is read (1 the light, 2 the transparency), onto the brightest part (1), how much color.
@compute @workgroup_size(16, 16)
fn fx_flare_sense(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let at0 = vec2<f32>(pf(K), pf(K + 1u));
    let zone = pf(K + 2u);
    let threshold = pf(K + 3u);
    let soft = pf(K + 4u);
    let mode = pu(K + 5u);
    var weight = 0.0;
    var lit = 0.0;
    var at = vec2<f32>(0.0);
    var color = vec3<f32>(0.0);
    var sum = 0.0;
    for (var j = 0; j < 24; j++) {
        for (var i = 0; i < 24; i++) {
            let p = (vec2<f32>(f32(i), f32(j)) + 0.5) / 24.0 * 2.0 - 1.0;
            let d = p.x * p.x + p.y * p.y;
            if (d >= 1.0) { continue; }
            let k = 1.0 - d;
            let px = get_a_clamped(i32(floor(clamp(at0.x + p.x * zone, -1.0, 1e6))), i32(floor(clamp(at0.y + p.y * zone, -1.0, 1e6))));
            let bright = luma709(px.rgb);
            var seen = 1.0 - px.a;
            if (mode != 2u) { seen = of_ramp(bright, threshold - soft, threshold + soft); }
            weight += k;
            lit += k * seen;
            let pull = k * seen * seen * (0.02 + bright * bright);
            sum += pull;
            at += p * pull;
            color += px.rgb * pull;
        }
    }
    let share = lit / max(weight, 1e-6);
    var shows = 1.0;
    if (mode == 2u) { shows = share; } else if (mode == 1u) { shows = min(share * 12.0, 1.0); }
    var shift = vec2<f32>(0.0);
    var tint = vec3<f32>(1.0);
    if (sum > 1e-6) {
        if (pf(K + 6u) > 0.5) { shift = at / sum * zone; }
        let c = color / sum;
        let top = max(max(max(c.r, c.g), c.b), 1e-4);
        tint = vec3<f32>(1.0) + (of_decode(clamp(c / top, vec3<f32>(0.0), vec3<f32>(1.0))) - vec3<f32>(1.0)) * pf(K + 7u);
    }
    if (id.x == 0u) { img_out[id.y * out_w()] = vec4<f32>(shows, shift.x, shift.y, 0.0); } else { img_out[id.y * out_w() + id.x] = vec4<f32>(tint, 0.0); }
}

/// The flare (`flare::draw`). K: the side of the tiles (pixels), how many across, where the starts
/// of their lists are in T, where the lists are, the blending, 1 if `img_b` holds what was read in
/// the picture (`fx_flare_sense`). T: the shapes, their rays, the starts, the lists.
@compute @workgroup_size(16, 16)
fn fx_open_flare(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    var shift = vec2<f32>(0.0);
    var tint = vec3<f32>(1.0);
    if (pu(K + 5u) == 1u) {
        let seen = img_b[0];
        shift = seen.yz;
        tint = img_b[1].rgb * seen.x;
    }
    let side = pu(K);
    let tile = pu(K + 2u) + (id.y / side) * pu(K + 1u) + id.x / side;
    let lists = pu(K + 3u);
    let from_ = u32(T[tile]);
    let to_ = u32(T[tile + 1u]);
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    var l = vec3<f32>(0.0);
    for (var j = from_; j < to_; j++) {
        l += of_shape(u32(T[lists + j]) * OF_STRIDE, x, y, shift);
    }
    img_out[i] = of_laid(img_a[i], l * tint, pu(K + 4u));
}
