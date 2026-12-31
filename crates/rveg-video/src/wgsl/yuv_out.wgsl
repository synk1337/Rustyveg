// Rustyveg — a rendered frame to the samples an encoder takes (port of `yuv::Coding::code`): the
// luma plane, then Cb and Cr by turns.
//
// Samples are written as 32-bit words: four of 8 bits or two of 16, the first in the low bits, one
// plane after the other without padding.

struct Params { v: array<vec4<f32>, 64> }

@group(0) @binding(0) var<storage, read> pixels: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> samples: array<u32>;
@group(0) @binding(3) var<uniform> P: Params;

fn pf(i: u32) -> f32 { return P.v[i >> 2u][i & 3u]; }
fn pu(i: u32) -> u32 { return u32(pf(i)); }
fn p3(i: u32) -> vec3<f32> { return vec3<f32>(pf(i), pf(i + 1u), pf(i + 2u)); }

fn fpow(x: vec3<f32>, p: f32) -> vec3<f32> { return select(vec3<f32>(0.0), exp2(p * log2(max(x, vec3<f32>(1e-30)))), x > vec3<f32>(0.0)); }

/// `display_decode`: gamma 2.4 with a linear toe.
fn display_decode(c: vec3<f32>) -> vec3<f32> {
    let a = abs(c);
    let x = select(a / 56.23413, fpow(a, 2.4), a >= vec3<f32>(0.05623413));
    return select(x, -x, c < vec3<f32>(0.0));
}

fn pq(nits: vec3<f32>) -> vec3<f32> {
    let y = fpow(nits / 10000.0, 0.15930176);
    return fpow((0.8359375 + 18.851563 * y) / (1.0 + 18.6875 * y), 78.84375);
}

fn hlg(e: vec3<f32>) -> vec3<f32> {
    let low = sqrt(3.0 * e);
    let high = 0.17883277 * log(max(12.0 * e - 0.28466892, vec3<f32>(1e-6))) + 0.5599107;
    return select(high, low, e <= vec3<f32>(1.0 / 12.0));
}

/// The signal of a pixel, its place kept within the picture (`Hdr::encode` in HDR).
fn signal(x: i32, y: i32) -> vec3<f32> {
    let w = i32(pu(0u));
    return signal_of(pixels[clamp(y, 0, i32(pu(1u)) - 1) * w + clamp(x, 0, w - 1)].rgb);
}

fn signal_of(c: vec3<f32>) -> vec3<f32> {
    let mode = pu(6u);
    if (mode == 0u) { return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)); }
    let peak = pf(19u);
    let lin = display_decode(c);
    let nits = clamp(vec3<f32>(dot(p3(10u), lin), dot(p3(13u), lin), dot(p3(16u), lin)), vec3<f32>(0.0), vec3<f32>(peak));
    if (mode == 1u) { return clamp(pq(nits), vec3<f32>(0.0), vec3<f32>(1.0)); }
    let l = dot(vec3<f32>(0.2627, 0.6780, 0.0593), nits);
    if (l <= 0.0) { return vec3<f32>(0.0); }
    let g = pf(20u);
    return clamp(hlg(nits * (exp2((1.0 - g) / g * log2(l / peak)) / peak)), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn weights() -> vec3<f32> { return vec3<f32>(pf(8u), 1.0 - pf(8u) - pf(9u), pf(9u)); }

fn luma(x: i32, y: i32) -> u32 {
    let l = dot(weights(), signal(x, y));
    if (pf(4u) > 0.0) { return u32(l * 876.0 + 64.5) << 6u; }
    return u32(l * 219.0 + 16.5);
}

/// A line's share of the chroma of the pair whose first pixel is `x`: the average of the colors
/// around, by `yuv::TAPS`.
fn around(x: i32, y: i32) -> vec3<f32> {
    return (signal(x - 3, y) + signal(x + 3, y)) * (-1.0 / 32.0) + (signal(x - 1, y) + signal(x + 1, y)) * (9.0 / 32.0) + signal(x, y) * 0.5;
}

/// Cb then Cr of the pair `x`, on the line `y` of the chroma.
fn chroma(x: i32, y: i32) -> vec2<u32> {
    var c: vec3<f32>;
    if (pf(5u) > 0.0) { c = around(2 * x, y); } else { c = (around(2 * x, 2 * y) + around(2 * x, 2 * y + 1)) * 0.5; }
    let l = dot(weights(), c);
    let uv = clamp(vec2<f32>((c.b - l) * 0.5 / (1.0 - pf(9u)), (c.r - l) * 0.5 / (1.0 - pf(8u))), vec2<f32>(-0.5), vec2<f32>(0.5));
    if (pf(4u) > 0.0) { return vec2<u32>(uv * 896.0 + 512.5) << vec2<u32>(6u); }
    return vec2<u32>(uv * 224.0 + 128.5);
}

/// Half of a pixel with all its colors, and its transparency if it is kept: red and green, then blue and alpha.
fn whole(i: u32) -> u32 {
    let at = i >> 1u;
    if (at >= pu(0u) * pu(1u)) { return 0u; }
    var a = 1.0;
    if (pu(7u) == 2u) { a = clamp(pixels[at].a, 0.0, 1.0); }
    var c = vec3<f32>(0.0);
    if (a > 0.0) { c = signal_of(pixels[at].rgb / a); }
    let v = vec4<u32>(vec4<f32>(c, a) * 65535.0 + 0.5);
    if ((i & 1u) == 0u) { return v.r | (v.g << 16u); }
    return v.b | (v.a << 16u);
}

/// Parameters: 0 and 1 size of the picture, 2 and 3 once coded, 4 in 10 bits, 5 chroma halved across
/// only, 6 signal (0 SDR, 1 PQ, 2 HLG), 7 colors (0 halved, 1 all of them, 2 and what is transparent), 8 and 9 weights of the red and the blue, 10 to 18 matrix to
/// Rec.2020 in cd/m², 19 peak, 20 HLG gamma. One call per word: `id.x` + `id.y` × 1024.
@compute @workgroup_size(16, 16)
fn yuv_out(@builtin(global_invocation_id) id: vec3<u32>) {
    let word = id.y * 1024u + id.x;
    if (id.x >= 1024u || word >= arrayLength(&samples)) { return; }
    if (pf(7u) > 0.0) {
        samples[word] = whole(word);
        return;
    }
    let w = pu(2u);
    let total = w * pu(3u);
    let per = select(4u, 2u, pf(4u) > 0.0);
    let bits = 32u / per;
    var out = 0u;
    let first = word * per;
    for (var k = 0u; k < per; k++) {
        let i = first + k;
        var v = 0u;
        if (i < total) {
            v = luma(i32(i % w), i32(i / w));
        } else {
            // Two samples of the same pair at once.
            let c = i - total;
            let two = chroma(i32((c % w) / 2u), i32(c / w));
            v = two.x | (two.y << bits);
            k++;
        }
        out |= v << ((i & (per - 1u)) * bits);
    }
    samples[word] = out;
}
