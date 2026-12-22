// Rustyveg — the samples of a decoded frame to floating-point RGBA pixels (port of
// `yuv::Planes::to_frame`).
//
// Samples are read as 32-bit words: four samples of 8 bits or two of 16, the first in
// the low bits, one plane after the other without padding.

struct Params { v: array<vec4<f32>, 64> }

@group(0) @binding(0) var<storage, read> samples: array<u32>;
@group(0) @binding(2) var<storage, read_write> pixels: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> P: Params;

fn pf(i: u32) -> f32 { return P.v[i >> 2u][i & 3u]; }
fn pu(i: u32) -> u32 { return u32(pf(i)); }

fn sample_at(i: u32) -> f32 {
    if (pu(6u) == 2u) { return f32((samples[i >> 1u] >> ((i & 1u) * 16u)) & 0xffffu); }
    return f32((samples[i >> 2u] >> ((i & 3u) * 8u)) & 0xffu);
}

/// Weights of the four samples around a point (`yuv::cubic`).
fn cubic(t: f32) -> vec4<f32> {
    let a = -0.6;
    let x = vec4<f32>(1.0 + t, t, 1.0 - t, 2.0 - t);
    let near = ((a + 2.0) * x - (a + 3.0)) * x * x + 1.0;
    let far = ((a * x - 5.0 * a) * x + 8.0 * a) * x - 4.0 * a;
    return vec4<f32>(far.x, near.y, near.z, far.w);
}

/// Parameters: 0 width, 1 height, 2 and 3 those of the chroma planes, 4 and 5 pixels per chroma
/// sample across and down, 6 bytes per sample, 8 to 11 scale and offset of the luma then of the
/// chroma, 12 and 13 weights of the red and the blue.
@compute @workgroup_size(16, 16)
fn yuv_in(@builtin(global_invocation_id) id: vec3<u32>) {
    let w = pu(0u);
    let h = pu(1u);
    if (id.x >= w || id.y >= h) { return; }
    let cw = pu(2u);
    let ch = pu(3u);
    // Where the pixel falls among the chroma samples: on the first of the two pixels across,
    // midway between the two lines down.
    var cx = i32(id.x);
    var tx = 0.0;
    if (pu(4u) == 2u) {
        cx = i32(id.x / 2u);
        tx = f32(id.x & 1u) * 0.5;
    }
    var cy = i32(id.y);
    var ty = 0.0;
    if (pu(5u) == 2u) {
        cy = i32(id.y / 2u) - 1 + i32(id.y & 1u);
        ty = 0.75 - 0.5 * f32(id.y & 1u);
    }
    let wx = cubic(tx);
    let wy = cubic(ty);
    var c = vec2<f32>(0.0);
    for (var j = 0; j < 4; j++) {
        if (wy[j] == 0.0) { continue; }
        let y = u32(clamp(cy - 1 + j, 0, i32(ch) - 1));
        for (var i = 0; i < 4; i++) {
            let k = wx[i] * wy[j];
            if (k == 0.0) { continue; }
            let at = w * h + y * cw + u32(clamp(cx - 1 + i, 0, i32(cw) - 1));
            c += k * vec2<f32>(sample_at(at), sample_at(at + cw * ch));
        }
    }
    c = c * pf(10u) + pf(11u);
    let y = sample_at(id.y * w + id.x) * pf(8u) + pf(9u);
    let kr = pf(12u);
    let kb = pf(13u);
    let r = y + 2.0 * (1.0 - kr) * c.y;
    let b = y + 2.0 * (1.0 - kb) * c.x;
    let g = y - (kb * 2.0 * (1.0 - kb) * c.x + kr * 2.0 * (1.0 - kr) * c.y) / (1.0 - kr - kb);
    pixels[id.y * w + id.x] = vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
