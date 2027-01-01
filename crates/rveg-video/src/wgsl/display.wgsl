// Rustyveg — conversion of a rendered frame to 8-bit pixels for the editor screen
// (port of `preview::display_rgb` and of the scopes' HDR signal), and what the scopes measure on it.
//
// Parameters: 0 width, 1 height, 2 mode (0 SDR, 1 HDR preview, 2 HDR signal), 3 extent of the HDR
// preview, 4 peak value. Output: one word per pixel, bytes R, G, B, 255. Mode 2: `T` holds the
// signal table (2048 values from 0 to 255).

struct Params { v: array<vec4<f32>, 64> }

@group(0) @binding(0) var<storage, read> img_a: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> out8: array<u32>;
@group(0) @binding(3) var<uniform> P: Params;
@group(0) @binding(4) var<storage, read> T: array<f32>;

fn pf(i: u32) -> f32 { return P.v[i >> 2u][i & 3u]; }

fn fpow(x: f32, p: f32) -> f32 {
    if (x > 0.0) { return exp2(p * log2(x)); }
    return 0.0;
}

fn copysign(m: f32, s: f32) -> f32 { return select(abs(m), -abs(m), s < 0.0); }

fn display_encode(x: f32) -> f32 {
    let a = abs(x);
    var y: f32;
    if (a >= 0.001) { y = fpow(a, 1.0 / 2.4); } else { y = a * 56.23413; }
    return copysign(y, x);
}

fn display_decode(y: f32) -> f32 {
    let a = abs(y);
    var x: f32;
    if (a >= 0.05623413) { x = fpow(a, 2.4); } else { x = a / 56.23413; }
    return copysign(x, y);
}

/// `Hdr::to_sdr`: highlights gently brought back under 1.0.
fn to_sdr(c: vec3<f32>) -> vec3<f32> {
    if (max(max(c.r, c.g), c.b) <= 0.887038) { return c; }
    let lin = vec3<f32>(display_decode(c.r), display_decode(c.g), display_decode(c.b));
    let m = max(max(lin.r, lin.g), lin.b);
    let k = 0.75;
    let u = (m - k) / (1.0 - k);
    let w = pf(3u);
    let f = k + (1.0 - k) * min(u * (1.0 + u / (w * w)) / (1.0 + u), 1.0);
    let r = f / m;
    return vec3<f32>(display_encode(lin.r * r), display_encode(lin.g * r), display_encode(lin.b * r));
}

fn q8(v: f32) -> u32 { return u32(clamp(v, 0.0, 1.0) * 255.0 + 0.5); }

fn code(v: f32) -> u32 {
    let top = pf(4u);
    return u32(T[u32(clamp(v / top, 0.0, 1.0) * 2047.0 + 0.5)]);
}

@compute @workgroup_size(16, 16)
fn display(@builtin(global_invocation_id) id: vec3<u32>) {
    let w = u32(pf(0u));
    if (id.x >= w || id.y >= u32(pf(1u))) { return; }
    let i = id.y * w + id.x;
    let p = img_a[i];
    var rgb: vec3<u32>;
    switch u32(pf(2u)) {
        case 1u: {
            let c = to_sdr(p.rgb);
            rgb = vec3<u32>(q8(c.r), q8(c.g), q8(c.b));
        }
        case 2u: { rgb = vec3<u32>(code(p.r), code(p.g), code(p.b)); }
        default: { rgb = vec3<u32>(q8(p.r), q8(p.g), q8(p.b)); }
    }
    out8[i] = rgb.x | (rgb.y << 8u) | (rgb.z << 16u) | (255u << 24u);
}

// ---------------------------------------------------------------------------------------------
// The scopes (port of `scope::Plan::count`): how many pixels fall on each of their points.
//
// Parameters: 0 width, 1 height, 2 HDR, 3 extent of the HDR preview, 4 level of white, 5 scopes
// wanted (bits), 6 highest level, 7 one over the span of the levels, 8 columns of the waveform,
// 9 columns of a color of the parade, 10 to 13 where the counts of each scope start.

@group(0) @binding(2) var<storage, read_write> counts: array<atomic<u32>>;

const ROWS: u32 = 512u;
const SIDE: u32 = 512u;
const REACH: f32 = 240.0;
const BINS: u32 = 256u;
const HALF_STEP: f32 = 0.0019607844;

fn luma(c: vec3<f32>) -> f32 { return 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b; }

/// Image value to the PQ signal of its luminance (`Hdr::pq_signal`).
fn pq(v: f32) -> f32 {
    let y = fpow(max(display_decode(v) * 0.0203, 0.0), 0.15930176);
    return fpow((0.8359375 + 18.851563 * y) / (1.0 + 18.6875 * y), 78.84375);
}

fn cell(v: f32, n: u32) -> u32 { return u32(clamp(v + 0.5, 0.0, f32(n - 1u))); }
fn level_row(v: f32) -> u32 { return cell((pf(6u) - v) * pf(7u) * f32(ROWS - 1u), ROWS); }

@compute @workgroup_size(16, 16)
fn measure(@builtin(global_invocation_id) id: vec3<u32>) {
    let w = u32(pf(0u));
    if (id.x >= w || id.y >= u32(pf(1u))) { return; }
    let c = img_a[id.y * w + id.x].rgb;
    var v = c;
    var shown = c;
    if (pf(2u) > 0.5) {
        v = vec3<f32>(pq(c.r), pq(c.g), pq(c.b));
        shown = to_sdr(c);
    }
    let y = luma(v);
    let wanted = u32(pf(5u));
    if ((wanted & 1u) != 0u) {
        let n = u32(pf(8u));
        atomicAdd(&counts[u32(pf(10u)) + level_row(y) * n + id.x * n / w], 1u);
    }
    if ((wanted & 2u) != 0u) {
        let n = u32(pf(9u));
        let at = u32(pf(11u)) + id.x * n / w;
        atomicAdd(&counts[at + level_row(v.r) * 3u * n], 1u);
        atomicAdd(&counts[at + level_row(v.g) * 3u * n + n], 1u);
        atomicAdd(&counts[at + level_row(v.b) * 3u * n + 2u * n], 1u);
    }
    if ((wanted & 4u) != 0u) {
        let l = luma(shown);
        let x = cell(f32(SIDE) * 0.5 + (shown.b - l) / 1.8556 * 2.0 * REACH, SIDE);
        let down = cell(f32(SIDE) * 0.5 - (shown.r - l) / 1.5748 * 2.0 * REACH, SIDE);
        atomicAdd(&counts[u32(pf(12u)) + down * SIDE + x], 1u);
    }
    if ((wanted & 8u) != 0u) {
        let at = u32(pf(13u));
        let top = f32(BINS - 1u);
        atomicAdd(&counts[at + cell(v.r * top, BINS)], 1u);
        atomicAdd(&counts[at + BINS + cell(v.g * top, BINS)], 1u);
        atomicAdd(&counts[at + 2u * BINS + cell(v.b * top, BINS)], 1u);
        atomicAdd(&counts[at + 3u * BINS + cell(y * top, BINS)], 1u);
        let most = max(max(v.r, v.g), v.b);
        if (most >= pf(4u) - HALF_STEP) { atomicAdd(&counts[at + 4u * BINS], 1u); }
        if (most <= HALF_STEP) { atomicAdd(&counts[at + 4u * BINS + 1u], 1u); }
    }
}
