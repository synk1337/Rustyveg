// Rustyveg — correction layers (port of `secondary::apply_layers`), compiled with `grade.wgsl`.
//
// Between the passes, a picture holds straight colors, and in its fourth value the mask of the layer
// being computed. Each group of layers reads the same picture (`img_a`) and adds its corrections up
// in another (`img_b`).
//
// Parameters of `layer`, after those of a grade (0 to 111): 113 opacity, 114 windows packed at the
// start of T, 115 qualifier (0 none, 1 read here, 2 already in the fourth value, blurred), then the
// qualifier as `layer_key` has it from K, 131 correction (0: none, only its mask counts).
//
// Qualifier, from `q`: 0 by hue, 1 center, 2 half width, 3 softness, 4 by saturation, 5 low,
// 6 high, 7 softness, 8 by luminance, 9 low, 10 high, 11 softness, 12 inverted, 13 black cut,
// 14 what is left between the black and white cuts.

fn in_band(x: f32, lo: f32, hi: f32, soft0: f32) -> f32 {
    let soft = max(soft0, 1e-4);
    var m = 1.0;
    if (lo > 0.0) { m = gsmoothstep(lo - soft, lo, x); }
    if (hi < 1.0) { m = m * (1.0 - gsmoothstep(hi, hi + soft, x)); }
    return m;
}

/// `Qualifier::weight`.
fn qualified(q: u32, c0: vec3<f32>) -> f32 {
    let c = max(c0, vec3<f32>(0.0));
    let hs = hue_sat(c);
    var m = 1.0;
    if (pf(q) > 0.5) {
        let turn = hs.x - pf(q + 1u);
        let d = turn - floor(turn);
        let half = pf(q + 2u);
        m = 1.0 - gsmoothstep(half, half + pf(q + 3u), min(d, 1.0 - d));
    }
    if (pf(q + 4u) > 0.5) { m = m * in_band(hs.y, pf(q + 5u), pf(q + 6u), pf(q + 7u)); }
    if (pf(q + 8u) > 0.5) { m = m * in_band(luma709(c), pf(q + 9u), pf(q + 10u), pf(q + 11u)); }
    return m;
}

/// The colors of `img_b`, with the mask the qualifier (from K) finds in those of `img_a`.
@compute @workgroup_size(16, 16)
fn layer_key(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = vec4<f32>(img_b[i].rgb, qualified(K, img_a[i].rgb));
}

/// A moving average of the mask (`secondary::box_blur3`, one direction of one pass), the colors as
/// they are. K: 0 across, 1 down; K + 1: pixels taken on each side.
@compute @workgroup_size(16, 16)
fn layer_soft(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let w = out_w();
    let i = id.y * w + id.x;
    let down = pu(K) == 1u;
    let at = select(id.x, id.y, down);
    let last = select(w, out_h(), down) - 1u;
    let n = pu(K + 1u);
    let from_ = at - min(at, n);
    let to_ = min(at + n, last);
    let start = select(id.y * w, id.x, down);
    let stride = select(1u, w, down);
    var sum = 0.0;
    for (var k = from_; k <= to_; k = k + 1u) { sum = sum + img_a[start + k * stride].a; }
    img_out[i] = vec4<f32>(img_a[i].rgb, sum / f32(to_ - from_ + 1u));
}

/// One layer: its correction of the colors of `img_a`, as much as its mask says, added to `img_b`.
@compute @workgroup_size(16, 16)
fn layer(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let c = img_a[i].rgb;
    let b = img_b[i];
    var m = 1.0;
    let key = gu(115u);
    if (key > 0u) {
        let q = G + 116u;
        if (key == 1u) { m = qualified(q, c); } else { m = b.a; }
        // Without cuts, what is left is whole and this only bounds the mask.
        m = clamp((m - pf(q + 13u)) / pf(q + 14u), 0.0, 1.0);
        if (pf(q + 12u) > 0.5) { m = 1.0 - m; }
    }
    m = m * g(113u);
    let windows = gu(114u);
    if (windows > 0u) {
        let h = f32(out_h());
        let pixel = 1.0 / h;
        m = m * mask_weight(windows, (f32(id.x) + 0.5 - f32(out_w()) * 0.5) * pixel, (f32(id.y) + 0.5 - h * 0.5) * pixel, pixel);
    }
    var out = b.rgb;
    if (m > 1e-5 && gon(131u)) { out = out + (graded(c) - c) * m; }
    img_out[i] = vec4<f32>(out, m);
}

/// The mask of the last layer (the fourth value) in place of the picture. K: 1 in black and white,
/// 0 the rest of the picture in gray.
@compute @workgroup_size(16, 16)
fn layer_view(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let c = img_a[i];
    if (pf(K) > 0.5) { img_out[i] = vec4<f32>(c.aaa, c.a); return; }
    let grey = luma709(c.rgb) * 0.45 + 0.12;
    img_out[i] = vec4<f32>(vec3<f32>(grey) + (c.rgb - grey) * c.a, c.a);
}

/// The colors of `img_b` back in the picture they come from (`img_a`): its alpha, and as much of its
/// own colors as the strength (K) leaves.
@compute @workgroup_size(16, 16)
fn layer_end(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    var c = img_b[i].rgb;
    if (pf(K) < 1.0) { c = lerp3(straight(p), c, pf(K)); }
    img_out[i] = premul(c, p.a);
}
