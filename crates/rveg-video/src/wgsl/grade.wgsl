// Rustyveg — primary grading (port of `color::GradeOp::pixel`).
//
// Parameters (from K, laid out by `GradeOp::gpu`):
//   0 source → AP1 matrix (9), 9 AP1 → Rec.709 matrix (9), 18 linear gains (3),
//   21 offset (3), 24 contrast, 25 pivot, 26/29/32 log wheels (3 × 3), 35 low range,
//   36 high range, 37 input space, 38 "data" levels, 39 code-value formula,
//   40 scene stages, 41 ACEScct stages, 42 log wheels, 43 rendering, 44-45 rendering settings,
//   46 lift/gamma/gain, 47 lift (3), 50 gain (3), 53 1/gamma (3), 56 tone curves,
//   57 color stage, 58 saturation, 59 vibrance, 60 LUT stage, 61 LUT intensity,
//   62 size, 63 3D LUT, 64 domain min (3), 67 domain max (3), 70 start in T,
//   71 intensity, 72 neutral correction (112: straight colors out, for the layers), 73 AP1 luminance (3), 76 nine curves (start, points,
//   extended, circular): master, R, G, B, hue/hue, hue/sat., hue/lum.,
//   lum./sat., sat./sat.

const G: u32 = K;

fn g(i: u32) -> f32 { return pf(G + i); }
fn gu(i: u32) -> u32 { return u32(pf(G + i)); }
fn g3(i: u32) -> vec3<f32> { return p3(G + i); }
fn gon(i: u32) -> bool { return pf(G + i) > 0.5; }

fn mat(i: u32, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        g(i) * v.x + g(i + 1u) * v.y + g(i + 2u) * v.z,
        g(i + 3u) * v.x + g(i + 4u) * v.y + g(i + 5u) * v.z,
        g(i + 6u) * v.x + g(i + 7u) * v.y + g(i + 8u) * v.z,
    );
}

const LOG2_10: f32 = 3.321928;
const LOG2_E: f32 = 1.442695;

fn gpow(x: f32, p: f32) -> f32 {
    if (x > 0.0) { return min(fpow(x, p), 65504.0); }
    return x;
}

fn lin_to_cct(x: f32) -> f32 {
    if (x <= 0.0078125) { return 10.540237 * x + 0.07290553; }
    return (log2(x) + 9.72) / 17.52;
}

fn cct_to_lin(y: f32) -> f32 {
    if (y <= 0.15525114) { return (y - 0.07290553) / 10.540237; }
    return min(exp2(y * 17.52 - 9.72), 65504.0);
}

fn pq_eotf(y: f32) -> f32 {
    let m1 = 0.15930176;
    let m2 = 78.84375;
    let c1 = 0.8359375;
    let c2 = 18.851563;
    let c3 = 18.6875;
    let e = fpow(y, 1.0 / m2);
    return fpow(max(e - c1, 0.0) / (c2 - c3 * e), 1.0 / m1) * 10000.0;
}

fn hlg_inverse_oetf(y0: f32) -> f32 {
    let a = 0.17883277;
    let b = 0.28466892;
    let c = 0.5599107;
    let y = max(y0, 0.0);
    if (y <= 0.5) { return y * y / 3.0; }
    return (exp2((y - c) / a * LOG2_E) + b) / 12.0;
}

/// Decoded value → value expected by the input space's formula.
fn signal(v: f32) -> f32 {
    var code = v;
    if (!gon(38u)) { code = (v * 876.0 + 64.0) / 1023.0; }
    if (gon(39u)) { return code; }
    return (code * 1023.0 - 64.0) / 876.0;
}

/// `ColorSpace::decode` (same numbering as `ColorSpace::gpu_id`).
fn decode(space: u32, y: f32) -> f32 {
    switch space {
        case 1u: {
            let a = abs(y);
            var l: f32;
            if (a <= 0.04045) { l = a / 12.92; } else { l = fpow((a + 0.055) / 1.055, 2.4); }
            return copysign(l, y);
        }
        case 2u: { return hlg_inverse_oetf(y) * 3.74; }
        case 3u: { return pq_eotf(y) / 145.0; }
        case 4u: {
            if (y >= 171.2103 / 1023.0) { return exp2((y * 1023.0 - 420.0) / 261.5 * LOG2_10) * 0.19 - 0.01; }
            return (y * 1023.0 - 95.0) * 0.01125 / (171.2103 - 95.0);
        }
        case 5u: {
            if (y < 0.181) { return (y - 0.125) / 5.6; }
            return exp2((y - 0.598206) / 0.241514 * LOG2_10) - 0.00873;
        }
        case 6u: {
            if (y > 5.367655 * 0.010591 + 0.092809) { return (exp2((y - 0.385537) / 0.24719 * LOG2_10) - 0.052272) / 5.555556; }
            return (y - 0.092809) / 5.367655;
        }
        case 7u: {
            if (y >= 0.0) { return (exp2(14.0 * (y - 0.092864125) / 0.9071359 + 6.0) - 64.0) / 2231.8263; }
            return y * 0.1135972 + -0.018057;
        }
        case 8u: {
            let k = 87.09937;
            let a = 0.24136077;
            let c = 0.092864125;
            var x: f32;
            if (y < c) { x = -(exp2((c - y) / a * LOG2_10) - 1.0) / k; } else { x = (exp2((y - c) / a * LOG2_10) - 1.0) / k; }
            return x * 0.9;
        }
        case 9u: {
            if (y >= 0.10053778) { return (exp2((y - 0.790453) / 0.344676 * LOG2_10) - 0.009468) / 0.555556; }
            return (y - 0.092864) / 8.735631;
        }
        case 10u: {
            if (y >= 0.10068669) { return (exp2((y - 0.384316) / 0.245281 * LOG2_10) - 0.064829) / 5.555556; }
            return (y - 0.092864) / 8.799461;
        }
        case 11u: {
            if (y >= 0.20855532) { return exp2((y - 0.69336945) / 0.08550479) - 0.00964052; }
            return sqrt(max(y, 0.0) / 47.287113) + -0.05641088;
        }
        case 12u: {
            if (y < 0.13388378) { return (y - 0.09246575) / 8.283606; }
            return exp2((y - 0.5300133) / 0.08692876 * LOG2_E) - 0.005494072;
        }
        case 13u: {
            if (y < 0.0) { return y / 15.1927 - 0.01; }
            return (exp2(y / 0.224282 * LOG2_10) - 1.0) / 155.97533 - 0.01;
        }
        case 14u: {
            if (y <= 0.0274067) { return y / 10.444269; }
            return exp2(y / 0.07329248 - 7.0) - 0.0075;
        }
        case 15u: {
            var x: f32;
            if (y < 0.04076162) {
                x = -(exp2((0.07623209 - y) / 0.4288991 * LOG2_10) - 1.0) / 14.98325;
            } else if (y <= 0.1053571) {
                x = (y - 0.07305936) / 2.3069815;
            } else {
                x = (exp2((y - 0.06988663) / 0.4288991 * LOG2_10) - 1.0) / 14.98325;
            }
            return x * 0.9;
        }
        case 16u: {
            if (y <= 0.14) { return (y - 0.0929) / 6.025; }
            return (exp2((3.89616 * y - 2.27752) * LOG2_10) - 0.0108) / 0.9892;
        }
        case 17u: {
            let a = 650.0 / 1023.0;
            let c = 150.0 / 1023.0;
            let d = 619.0 / 1023.0;
            if (y < 452.0 / 1023.0) { let q = y / a; return q * q * q - 0.0075; }
            return exp2((y - d) / c * LOG2_E);
        }
        case 18u: { return cct_to_lin(y); }
        default: { return display_decode(y); }
    }
}

fn filmic(x0: f32) -> f32 {
    let x = x0 * 0.6;
    if (x <= 0.0) { return x * (0.03 / 0.14); }
    return (x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14);
}

fn shoulder(d: f32, p: f32) -> f32 {
    let knee = 0.5 * p;
    if (d <= knee) { return d; }
    return knee + (p - knee) * (1.0 - exp(-(d - knee) / (p - knee)));
}

fn gsmoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = clamp((x - a) / (b - a), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

/// Monotone Hermite curve (`Spline::eval`); `h`: start in T, points, extended, circular.
fn spline(h: vec4<f32>, x0: f32) -> f32 {
    let off = u32(h.x);
    let n = u32(h.y);
    var x = x0;
    if (h.w > 0.5) { x = x - floor(x); }
    let ys = off + n;
    let ms = off + 2u * n;
    if (x <= T[off]) {
        if (h.z > 0.5) { return T[ys] + (x - T[off]) * T[ms]; }
        return T[ys];
    }
    if (x >= T[off + n - 1u]) {
        if (h.z > 0.5) { return T[ys + n - 1u] + (x - T[off + n - 1u]) * T[ms + n - 1u]; }
        return T[ys + n - 1u];
    }
    var k = 0u;
    for (var i = 1u; i < n - 1u; i++) {
        if (T[off + i] <= x) { k = i; } else { break; }
    }
    let hh = T[off + k + 1u] - T[off + k];
    let t = (x - T[off + k]) / hh;
    let t2 = t * t;
    let t3 = t * t * t;
    return (2.0 * t3 - 3.0 * t2 + 1.0) * T[ys + k] + (t3 - 2.0 * t2 + t) * hh * T[ms + k] + (-2.0 * t3 + 3.0 * t2) * T[ys + k + 1u] + (t3 - t2) * hh * T[ms + k + 1u];
}

fn curve(k: u32) -> vec4<f32> { return p4(G + 76u + 4u * k); }
fn has_curve(k: u32) -> bool { return pf(G + 77u + 4u * k) > 0.5; }

fn lut_at(off: u32, n: u32, r: u32, gg: u32, b: u32) -> vec3<f32> {
    let i = off + 3u * (r + gg * n + b * n * n);
    return vec3<f32>(T[i], T[i + 1u], T[i + 2u]);
}

/// `Lut::apply`: linear 1D, tetrahedral 3D.
fn lut(c: vec3<f32>) -> vec3<f32> {
    let n = gu(62u);
    let s = f32(n - 1u);
    let lo = g3(64u);
    let hi = g3(67u);
    let off = gu(70u);
    let u = clamp((c - lo) / (hi - lo), vec3<f32>(0.0), vec3<f32>(1.0)) * s;
    if (!gon(63u)) {
        var r: vec3<f32>;
        for (var i = 0u; i < 3u; i++) {
            let k = min(u32(u[i]), n - 2u);
            let f = u[i] - f32(k);
            let d0 = T[off + 3u * k + i];
            let d1 = T[off + 3u * (k + 1u) + i];
            r[i] = d0 + (d1 - d0) * f;
        }
        return r;
    }
    let ix = min(vec3<u32>(u), vec3<u32>(n - 2u));
    let fr = u.x - f32(ix.x);
    let fg = u.y - f32(ix.y);
    let fb = u.z - f32(ix.z);
    let c000 = lut_at(off, n, ix.x, ix.y, ix.z);
    let c111 = lut_at(off, n, ix.x + 1u, ix.y + 1u, ix.z + 1u);
    var a: vec3<f32>;
    var b: vec3<f32>;
    var wa: f32;
    var wb: f32;
    var wc: f32;
    if (fr > fg) {
        if (fg > fb) {
            a = lut_at(off, n, ix.x + 1u, ix.y, ix.z); b = lut_at(off, n, ix.x + 1u, ix.y + 1u, ix.z); wa = fr; wb = fg; wc = fb;
        } else if (fr > fb) {
            a = lut_at(off, n, ix.x + 1u, ix.y, ix.z); b = lut_at(off, n, ix.x + 1u, ix.y, ix.z + 1u); wa = fr; wb = fb; wc = fg;
        } else {
            a = lut_at(off, n, ix.x, ix.y, ix.z + 1u); b = lut_at(off, n, ix.x + 1u, ix.y, ix.z + 1u); wa = fb; wb = fr; wc = fg;
        }
    } else if (fb > fg) {
        a = lut_at(off, n, ix.x, ix.y, ix.z + 1u); b = lut_at(off, n, ix.x, ix.y + 1u, ix.z + 1u); wa = fb; wb = fg; wc = fr;
    } else if (fb > fr) {
        a = lut_at(off, n, ix.x, ix.y + 1u, ix.z); b = lut_at(off, n, ix.x, ix.y + 1u, ix.z + 1u); wa = fg; wb = fb; wc = fr;
    } else {
        a = lut_at(off, n, ix.x, ix.y + 1u, ix.z); b = lut_at(off, n, ix.x + 1u, ix.y + 1u, ix.z); wa = fg; wb = fr; wc = fb;
    }
    return c000 + wa * (a - c000) + wb * (b - a) + wc * (c111 - b);
}

/// Hue (0..1) and saturation of a color (`hue_sat`).
fn hue_sat(c: vec3<f32>) -> vec2<f32> {
    let mx = max(max(c.r, c.g), c.b);
    let mn = min(min(c.r, c.g), c.b);
    let d = mx - mn;
    var s = 0.0;
    if (mx > 1e-6) { s = clamp(d / mx, 0.0, 1.0); }
    if (d <= 1e-9) { return vec2<f32>(0.0, s); }
    var h: f32;
    if (mx == c.r) {
        let q = (c.g - c.b) / d;
        h = q - 6.0 * floor(q / 6.0);
    } else if (mx == c.g) {
        h = (c.b - c.r) / d + 2.0;
    } else {
        h = (c.r - c.g) / d + 4.0;
    }
    return vec2<f32>(h / 6.0, s);
}

/// `ColorStage::apply`: hue / saturation curves, saturation, vibrance.
fn color_stage(c: vec3<f32>) -> vec3<f32> {
    let y = luma709(c);
    var cb = (c.b - y) / 1.8556;
    var cr = (c.r - y) / 1.5748;
    let hs = hue_sat(c);
    let h = hs.x;
    let s = hs.y;
    var k = g(58u) * (1.0 + g(59u) * (1.0 - s));
    if (has_curve(5u)) { k *= 2.0 * clamp(spline(curve(5u), h), 0.0, 1.0); }
    if (has_curve(7u)) { k *= 2.0 * clamp(spline(curve(7u), clamp(y, 0.0, 1.0)), 0.0, 1.0); }
    if (has_curve(8u)) { k *= 2.0 * clamp(spline(curve(8u), s), 0.0, 1.0); }
    var yy = y;
    if (has_curve(6u)) { yy *= exp2(2.0 * (clamp(spline(curve(6u), h), 0.0, 1.0) - 0.5) * s); }
    if (has_curve(4u)) {
        let a = (clamp(spline(curve(4u), h), 0.0, 1.0) - 0.5) * 6.2831855;
        let sn = sin(a);
        let cs = cos(a);
        let ncb = cb * cs - cr * sn;
        let ncr = cb * sn + cr * cs;
        cb = ncb;
        cr = ncr;
    }
    cb *= k;
    cr *= k;
    let r = yy + 1.5748 * cr;
    let b = yy + 1.8556 * cb;
    return vec3<f32>(r, (yy - 0.2126 * r - 0.0722 * b) / 0.7152, b);
}

/// Primary correction, without the intensity mix (`GradeOp::base`).
fn base(src: vec3<f32>) -> vec3<f32> {
    var c = src;
    let stage = gu(60u);
    if (gon(40u)) {
        var s = src;
        if (stage == 1u) { s = lerp3(s, lut(s), g(61u)); }
        let space = gu(37u);
        var lin = mat(0u, vec3<f32>(decode(space, signal(s.r)), decode(space, signal(s.g)), decode(space, signal(s.b))));
        lin = lin * g3(18u);
        if (gon(41u)) {
            var x = vec3<f32>(lin_to_cct(lin.r), lin_to_cct(lin.g), lin_to_cct(lin.b));
            x = (x + g3(21u) - g(25u)) * g(24u) + g(25u);
            if (gon(42u)) {
                let l = 0.2722287 * x.r + 0.6740818 * x.g + 0.0536895 * x.b;
                let lo = g(35u);
                let hi = g(36u);
                let ws = 1.0 - gsmoothstep(lo - 0.08, lo + 0.08, l);
                let wh = gsmoothstep(hi - 0.08, hi + 0.08, l);
                let wm = max(1.0 - ws - wh, 0.0);
                x = x + ws * g3(26u) + wm * g3(29u) + wh * g3(32u);
            }
            lin = vec3<f32>(cct_to_lin(x.r), cct_to_lin(x.g), cct_to_lin(x.b));
        }
        switch gu(43u) {
            case 1u: { lin = vec3<f32>(filmic(lin.r), filmic(lin.g), filmic(lin.b)); }
            case 2u: { lin = lin * g(44u); }
            case 3u: {
                let k = g(44u);
                let p = g(45u);
                lin = vec3<f32>(shoulder(lin.r * k, p), shoulder(lin.g * k, p), shoulder(lin.b * k, p));
            }
            case 4u: {
                let e = lin / 3.74;
                let y = dot(g3(73u), e);
                var k = 0.0;
                if (y > 0.0) { k = g(44u) * fpow(y, g(45u) - 1.0) / 203.0; }
                lin = e * k;
            }
            default: {}
        }
        let d = mat(9u, lin);
        c = vec3<f32>(display_encode(d.r), display_encode(d.g), display_encode(d.b));
    } else if (stage == 1u) {
        c = lerp3(c, lut(c), g(61u));
    }
    if (gon(46u)) {
        let lift = g3(47u);
        let gain = g3(50u);
        let inv_gamma = g3(53u);
        for (var i = 0u; i < 3u; i++) {
            c[i] = gpow((c[i] + lift[i] * (1.0 - c[i])) * gain[i], inv_gamma[i]);
        }
    }
    if (gon(56u)) {
        for (var i = 0u; i < 3u; i++) {
            var v = c[i];
            if (has_curve(0u)) { v = spline(curve(0u), v); }
            if (has_curve(1u + i)) { v = spline(curve(1u + i), v); }
            c[i] = v;
        }
    }
    if (gon(57u)) { c = color_stage(c); }
    if (stage == 2u) { c = lerp3(c, lut(c), g(61u)); }
    return c;
}

/// `GradeOp::pixel`.
fn graded(src: vec3<f32>) -> vec3<f32> {
    let mix = g(71u);
    if (mix == 0.0 || gon(72u)) { return src; }
    let b = base(src);
    if (mix < 1.0) { return lerp3(src, b, mix); }
    return b;
}

@compute @workgroup_size(16, 16)
fn grade(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let whole = gon(112u);
    if (p.a <= 1e-6 && !whole) { img_out[i] = p; return; }
    let c = graded(straight(p));
    if (whole) { img_out[i] = vec4<f32>(c, 1.0); } else { img_out[i] = premul(c, p.a); }
}
