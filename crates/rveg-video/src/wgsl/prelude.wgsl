// Rustyveg — shared prelude of the render shaders (WGSL port of the CPU reference engine).
//
// A frame is an array of floating-point RGBA pixels with premultiplied alpha, stored row by row,
// like `Frame`. Each pass reads up to two frames (`img_a`, `img_b`), writes `img_out`, and
// receives its parameters in a block of 256 values (`P`) and, if needed, tables (`T`: curves,
// LUTs, blur kernel). The first 8 values of `P` describe the sizes: output (0, 1), frame a (2, 3),
// frame b (4, 5); the pass's own values start at `K`.

struct Params { v: array<vec4<f32>, 64> }

@group(0) @binding(0) var<storage, read> img_a: array<vec4<f32>>;
@group(0) @binding(1) var<storage, read> img_b: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> img_out: array<vec4<f32>>;
@group(0) @binding(3) var<uniform> P: Params;
@group(0) @binding(4) var<storage, read> T: array<f32>;

const K: u32 = 8u;

fn pf(i: u32) -> f32 { return P.v[i >> 2u][i & 3u]; }
fn pu(i: u32) -> u32 { return u32(pf(i)); }
fn p3(i: u32) -> vec3<f32> { return vec3<f32>(pf(i), pf(i + 1u), pf(i + 2u)); }
fn p4(i: u32) -> vec4<f32> { return vec4<f32>(pf(i), pf(i + 1u), pf(i + 2u), pf(i + 3u)); }

fn out_w() -> u32 { return pu(0u); }
fn out_h() -> u32 { return pu(1u); }
fn a_w() -> u32 { return pu(2u); }
fn a_h() -> u32 { return pu(3u); }
fn b_w() -> u32 { return pu(4u); }
fn b_h() -> u32 { return pu(5u); }

/// Pixel of `img_a`, transparent outside the frame.
fn get_a(x: i32, y: i32) -> vec4<f32> {
    if (x < 0 || y < 0 || x >= i32(a_w()) || y >= i32(a_h())) { return vec4<f32>(0.0); }
    return img_a[u32(y) * a_w() + u32(x)];
}

fn get_b(x: i32, y: i32) -> vec4<f32> {
    if (x < 0 || y < 0 || x >= i32(b_w()) || y >= i32(b_h())) { return vec4<f32>(0.0); }
    return img_b[u32(y) * b_w() + u32(x)];
}

/// Nearest pixel of `img_a` inside the frame (extended edges).
fn get_a_clamped(x: i32, y: i32) -> vec4<f32> {
    let cx = u32(clamp(x, 0, i32(a_w()) - 1));
    let cy = u32(clamp(y, 0, i32(a_h()) - 1));
    return img_a[cy * a_w() + cx];
}

fn get_b_clamped(x: i32, y: i32) -> vec4<f32> {
    let cx = u32(clamp(x, 0, i32(b_w()) - 1));
    let cy = u32(clamp(y, 0, i32(b_h()) - 1));
    return img_b[cy * b_w() + cx];
}

fn lerp4(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> { return a + (b - a) * t; }
fn lerp3(a: vec3<f32>, b: vec3<f32>, t: f32) -> vec3<f32> { return a + (b - a) * t; }

/// Bilinear sampling of `img_a` in pixel coordinates (center of pixel (0,0) at (0.5, 0.5)).
fn sample_a(x: f32, y: f32) -> vec4<f32> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let tx = fx - x0;
    let ty = fy - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    let top = lerp4(get_a(ix, iy), get_a(ix + 1, iy), tx);
    let bottom = lerp4(get_a(ix, iy + 1), get_a(ix + 1, iy + 1), tx);
    return lerp4(top, bottom, ty);
}

fn sample_b(x: f32, y: f32) -> vec4<f32> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let tx = fx - x0;
    let ty = fy - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    let top = lerp4(get_b(ix, iy), get_b(ix + 1, iy), tx);
    let bottom = lerp4(get_b(ix, iy + 1), get_b(ix + 1, iy + 1), tx);
    return lerp4(top, bottom, ty);
}

/// "Straight" color of a premultiplied pixel (black if transparent).
fn straight(p: vec4<f32>) -> vec3<f32> {
    if (p.a <= 1e-6) { return vec3<f32>(0.0); }
    return vec3<f32>(p.r / p.a, p.g / p.a, p.b / p.a);
}

fn premul(c: vec3<f32>, a: f32) -> vec4<f32> { return vec4<f32>(c * a, a); }

/// "source over destination" (Porter-Duff over).
fn over(s: vec4<f32>, d: vec4<f32>) -> vec4<f32> { return s + d * (1.0 - s.a); }

fn smooth01(x: f32) -> f32 { return x * x * (3.0 - 2.0 * x); }

fn luma709(c: vec3<f32>) -> f32 { return 0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b; }

/// x^p for x > 0 (0 otherwise).
fn fpow(x: f32, p: f32) -> f32 {
    if (x > 0.0) { return exp2(p * log2(x)); }
    return 0.0;
}

fn copysign(m: f32, s: f32) -> f32 { return select(abs(m), -abs(m), s < 0.0); }

const TOE: f32 = 0.001;
const TOE_Y: f32 = 0.05623413;
const TOE_SLOPE: f32 = 56.23413;

/// Gamma 2.4 display curve with a linear toe (like the CPU's `display_encode`).
fn display_encode(x: f32) -> f32 {
    let a = abs(x);
    var y: f32;
    if (a >= TOE) { y = fpow(a, 1.0 / 2.4); } else { y = a * TOE_SLOPE; }
    return copysign(y, x);
}

fn display_decode(y: f32) -> f32 {
    let a = abs(y);
    var x: f32;
    if (a >= TOE_Y) { x = fpow(a, 2.4); } else { x = a / TOE_SLOPE; }
    return copysign(x, y);
}

/// Id of the pixel being processed (outside the frame: `false`).
fn pixel_index(id: vec3<u32>) -> bool { return id.x < out_w() && id.y < out_h(); }
