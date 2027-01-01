// Rustyveg — on the window's side of the graphics card: a picture left there by the render engine
// (words of bytes R, G, B, 255: the output of `display`) put in a texture of the interface.

struct Params { w: u32, h: u32, threshold: u32, unused: u32 }

@group(0) @binding(0) var<storage, read> picture: array<u32>;
@group(0) @binding(1) var<uniform> P: Params;
@group(0) @binding(2) var shown: texture_storage_2d<rgba8unorm, write>;

@compute @workgroup_size(16, 16)
fn show(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= P.w || id.y >= P.h) { return; }
    textureStore(shown, id.xy, unpack4x8unorm(picture[id.y * P.w + id.x]));
}

/// Hatching on the highlights that are cut (port of `scopes::zebra_image`).
@compute @workgroup_size(16, 16)
fn zebra(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= P.w || id.y >= P.h) { return; }
    let c = picture[id.y * P.w + id.x];
    var out = vec4<f32>(0.0);
    if (max(max(c & 255u, (c >> 8u) & 255u), (c >> 16u) & 255u) >= P.threshold) {
        let a = 170.0 / 255.0;
        out = select(vec4<f32>(a), vec4<f32>(0.0, 0.0, 0.0, a), ((id.x + id.y) / 4u) % 2u == 0u);
    }
    textureStore(shown, id.xy, out);
}
