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

/// `pancrop::render_trail`: the average of the frame's positions while the shutter is open.
/// K: step x and y (source pixels per output pixel), angle, center x, center y at the start; the
/// same at the end; n; positions.
@compute @workgroup_size(16, 16)
fn place_trail(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let n = pu(K + 10u);
    let count = pu(K + 11u);
    let inv_n = 1.0 / f32(n);
    let half_w = f32(out_w()) / 2.0;
    let half_h = f32(out_h()) / 2.0;
    var acc = vec4<f32>(0.0);
    for (var k = 0u; k < count; k++) {
        let u = (f32(k) + 0.5) / f32(count);
        let step = mix(vec2<f32>(pf(K), pf(K + 1u)), vec2<f32>(pf(K + 5u), pf(K + 6u)), u);
        let angle = mix(pf(K + 2u), pf(K + 7u), u);
        let c = mix(vec2<f32>(pf(K + 3u), pf(K + 4u)), vec2<f32>(pf(K + 8u), pf(K + 9u)), u);
        let sn = sin(angle);
        let cs = cos(angle);
        for (var j = 0u; j < n; j++) {
            let dy = (f32(id.y) + (f32(j) + 0.5) * inv_n - half_h) * step.y;
            for (var i = 0u; i < n; i++) {
                let dx = (f32(id.x) + (f32(i) + 0.5) * inv_n - half_w) * step.x;
                acc = acc + sample_a(c.x + dx * cs - dy * sn, c.y + dx * sn + dy * cs);
            }
        }
    }
    img_out[id.y * out_w() + id.x] = acc / f32(n * n * count);
}

/// Opacity (fades) and average: all channels × K.
@compute @workgroup_size(16, 16)
fn gain(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_a[i] * pf(K);
}

/// Sum of a frame in linear light and of one on the display curve (motion blur).
@compute @workgroup_size(16, 16)
fn add_light(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_b[i];
    if (p.a <= 1e-6) { img_out[i] = img_a[i] + p; return; }
    let c = straight(p);
    img_out[i] = img_a[i] + premul(vec3<f32>(display_decode(c.r), display_decode(c.g), display_decode(c.b)), p.a);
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

// --- Compositing (`blend`) ------------------------------------------------------------------
// Modes, in the order of `BlendMode::all`: 0 normal, 1 darken, 2 multiply, 3 color burn,
// 4 linear burn, 5 darker color, 6 lighten, 7 screen, 8 color dodge, 9 add, 10 lighter color,
// 11 overlay, 12 soft light, 13 hard light, 14 vivid light, 15 linear light, 16 pin light,
// 17 hard mix, 18 difference, 19 exclusion, 20 subtract, 21 divide, 22 hue, 23 saturation,
// 24 color, 25 luminosity.

fn blend_lum(c: vec3<f32>) -> f32 { return 0.3 * c.r + 0.59 * c.g + 0.11 * c.b; }

fn blend_clip(c0: vec3<f32>) -> vec3<f32> {
    var c = c0;
    let l = blend_lum(c);
    let n = min(min(c.r, c.g), c.b);
    let x = max(max(c.r, c.g), c.b);
    if (n < 0.0 && l - n > 1e-6) { c = vec3<f32>(l) + (c - vec3<f32>(l)) * l / (l - n); }
    if (x > 1.0 && x - l > 1e-6) { c = vec3<f32>(l) + (c - vec3<f32>(l)) * (1.0 - l) / (x - l); }
    return c;
}

fn blend_set_lum(c: vec3<f32>, l: f32) -> vec3<f32> {
    let d = l - blend_lum(c);
    return blend_clip(c + vec3<f32>(d));
}

fn blend_sat(c: vec3<f32>) -> f32 { return max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b); }

fn blend_set_sat(c: vec3<f32>, s: f32) -> vec3<f32> {
    let n = min(min(c.r, c.g), c.b);
    let x = max(max(c.r, c.g), c.b);
    if (x > n) { return (c - vec3<f32>(n)) * s / (x - n); }
    return vec3<f32>(0.0);
}

fn color_burn1(b: f32, s: f32) -> f32 {
    if (b >= 1.0) { return 1.0; }
    if (s <= 0.0) { return 0.0; }
    return 1.0 - min((1.0 - b) / s, 1.0);
}

fn color_dodge1(b: f32, s: f32) -> f32 {
    if (b <= 0.0) { return 0.0; }
    if (s >= 1.0) { return 1.0; }
    return min(b / (1.0 - s), 1.0);
}

fn hard_light1(b: f32, s: f32) -> f32 {
    if (s <= 0.5) { return b * 2.0 * s; }
    let t = 2.0 * s - 1.0;
    return b + t - b * t;
}

fn soft_light1(b: f32, s: f32) -> f32 {
    if (s <= 0.5) { return b - (1.0 - 2.0 * s) * b * (1.0 - b); }
    var d: f32;
    if (b <= 0.25) { d = ((16.0 * b - 12.0) * b + 4.0) * b; } else { d = sqrt(b); }
    return b + (2.0 * s - 1.0) * (d - b);
}

fn vivid_light1(b: f32, s: f32) -> f32 {
    if (s <= 0.5) { return color_burn1(b, 2.0 * s); }
    return color_dodge1(b, 2.0 * s - 1.0);
}

fn pin_light1(b: f32, s: f32) -> f32 {
    if (s <= 0.5) { return min(b, 2.0 * s); }
    return max(b, 2.0 * s - 1.0);
}

fn hard_mix1(b: f32, s: f32) -> f32 { return select(0.0, 1.0, b + s >= 1.0); }

fn divide1(b: f32, s: f32) -> f32 {
    if (s <= 0.0) { return select(0.0, 1.0, b > 0.0); }
    return min(b / s, 1.0);
}

/// `blend::mix`: B(Cb, Cs) of the straight colors.
fn blend_mix(mode: u32, b0: vec3<f32>, s0: vec3<f32>) -> vec3<f32> {
    let plain = mode == 0u || mode == 1u || mode == 2u || mode == 5u || mode == 6u || mode == 7u || mode == 9u || mode == 10u || mode == 18u || mode == 20u;
    var b = b0;
    var s = s0;
    if (!plain) {
        b = clamp(b0, vec3<f32>(0.0), vec3<f32>(1.0));
        s = clamp(s0, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    switch mode {
        case 1u: { return min(b, s); }
        case 2u: { return b * s; }
        case 3u: { return vec3<f32>(color_burn1(b.r, s.r), color_burn1(b.g, s.g), color_burn1(b.b, s.b)); }
        case 4u: { return max(b + s - vec3<f32>(1.0), vec3<f32>(0.0)); }
        case 5u: { return select(b, s, blend_lum(s) < blend_lum(b)); }
        case 6u: { return max(b, s); }
        case 7u: { return b + s - b * s; }
        case 8u: { return vec3<f32>(color_dodge1(b.r, s.r), color_dodge1(b.g, s.g), color_dodge1(b.b, s.b)); }
        case 9u: { return b + s; }
        case 10u: { return select(b, s, blend_lum(s) > blend_lum(b)); }
        case 11u: { return vec3<f32>(hard_light1(s.r, b.r), hard_light1(s.g, b.g), hard_light1(s.b, b.b)); }
        case 12u: { return vec3<f32>(soft_light1(b.r, s.r), soft_light1(b.g, s.g), soft_light1(b.b, s.b)); }
        case 13u: { return vec3<f32>(hard_light1(b.r, s.r), hard_light1(b.g, s.g), hard_light1(b.b, s.b)); }
        case 14u: { return vec3<f32>(vivid_light1(b.r, s.r), vivid_light1(b.g, s.g), vivid_light1(b.b, s.b)); }
        case 15u: { return clamp(b + 2.0 * s - vec3<f32>(1.0), vec3<f32>(0.0), vec3<f32>(1.0)); }
        case 16u: { return vec3<f32>(pin_light1(b.r, s.r), pin_light1(b.g, s.g), pin_light1(b.b, s.b)); }
        case 17u: { return vec3<f32>(hard_mix1(b.r, s.r), hard_mix1(b.g, s.g), hard_mix1(b.b, s.b)); }
        case 18u: { return abs(b - s); }
        case 19u: { return b + s - 2.0 * b * s; }
        case 20u: { return max(b - s, vec3<f32>(0.0)); }
        case 21u: { return vec3<f32>(divide1(b.r, s.r), divide1(b.g, s.g), divide1(b.b, s.b)); }
        case 22u: { return blend_set_lum(blend_set_sat(s, blend_sat(b)), blend_lum(b)); }
        case 23u: { return blend_set_lum(blend_set_sat(b, blend_sat(s)), blend_lum(b)); }
        case 24u: { return blend_set_lum(s, blend_lum(b)); }
        case 25u: { return blend_set_lum(b, blend_lum(s)); }
        default: { return s; }
    }
}

/// `blend::layer_pixel`: source `s` mixed with backdrop `d`, as a layer to lay over `d`.
fn layer_pixel(mode: u32, d: vec4<f32>, s: vec4<f32>) -> vec4<f32> {
    if (mode == 0u) { return s; }
    if (mode == 9u) { return vec4<f32>(s.rgb + s.a * d.rgb, s.a); }
    if (s.a <= 0.0) { return vec4<f32>(0.0); }
    if (d.a <= 0.0) { return s; }
    let m = blend_mix(mode, straight(d), straight(s));
    let k = s.a * d.a;
    return vec4<f32>(s.rgb * (1.0 - d.a) + k * m, s.a);
}

/// `blend::composite`: layer `img_a` (opacity K, mode K+1) over the output, in place.
@compute @workgroup_size(16, 16)
fn composite(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let mode = pu(K + 1u);
    let s = img_a[i] * pf(K);
    if (s.a <= 0.0 && (mode != 9u || (s.r == 0.0 && s.g == 0.0 && s.b == 0.0))) { return; }
    let d = img_out[i];
    img_out[i] = over(layer_pixel(mode, d, s), d);
}

/// `blend::blended`: the layer `img_a` mixed with what lies beneath it (`img_b`) by mode K.
@compute @workgroup_size(16, 16)
fn blend_layer(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = layer_pixel(pu(K), img_b[i], img_a[i]);
}

/// The stack laid over black, in place.
@compute @workgroup_size(16, 16)
fn opaque(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = vec4<f32>(img_out[i].rgb, 1.0);
}

/// `blend::cut_out`: the track `img_a` where its matte `img_b` lets it through.
/// K: brightness (1) or alpha (0), inverted (1).
@compute @workgroup_size(16, 16)
fn matte(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let m = img_b[i];
    var c = m.a;
    if (pf(K) > 0.5) { c = luma709(m.rgb); }
    c = clamp(c, 0.0, 1.0);
    if (pf(K + 1u) > 0.5) { c = 1.0 - c; }
    img_out[i] = img_a[i] * c;
}

// --- Transitions (`transition::Transition::apply`) -------------------------------------------
// K: kind, progress p, then the kind's settings (`Transition::kernel_params`, which computes
// everything that depends on the progress only).
// 0 crossfade; 1 through a color (K+2..K+6); 2 linear and wave wipe (sine, cosine of the angle,
// softening, border, its color, then the waves: amplitude, count, phase); 3 iris (softening, cx,
// cy, reach, border); 4 clock (softening, cx, cy, full border, border in pixels; after its
// color, the blades); 6 zoom (zoom a, zoom b, mix, n, cx, cy; n zoom factors in T); 7 additive
// dissolve; 9 noise dissolve (cell, softening); 10 flash and strobe (gain, mix, color, lift);
// 11 opening from a center (shape, softening, cx, cy, rx, ry, borders u, v, diagonal, full);
// 13 blinds (vertical, count, softening, border); 14 checkerboard (cell, softening, border); 15 luma wipe (bright first,
// softening); 17 push, slide, whip pan, bounce (dx, dy, n, origin x, y of the output in the
// frame, what moves: 0 both, 1 b, 2 a; lay the still one under; n positions in T); 18 spin
// (zoom, mix, n, cx, cy; cos and sin in T, n for a then n for b); 19 glitch (step, band, block
// w, h, odds of a band, of a block, their shifts, split, b); 20 pixelate (block, mix); 21 ripple
// (amplitude, phase, waves, mix, cx, cy); 22 pictures in 3D: cube, flip, doors, swap (n, laid
// over each other, the picture under them: 0 none, 1 a, 2 b, its opacity, gloss, floor, eye,
// fade of the reflections, light x, y, z, shine; in T, 29 values per picture: b, shade,
// opacity, clip x from, to, y from, to, homography, then in 3D its pixel (0, 0), one pixel along
// x, along y, its normal, and for a reflection its strength); 23 page curl (direction
// x, y, fold, radius, shadow); 24 tiles (cell, flip, order, columns, rows); 25 light leak (mix,
// gain, then 3 lights: x, y, 1 / radius², color); 26 film burn (front, glow, strength, scale,
// salt, color); 27 light sweep (sine, cosine, edge, width, softening, glow, strength, color);
// 28 stretch and shake (mix, then where a and b are read: 6 values each, as in `smear`);
// 29 swirl and lens (twist, pull, radius, mix, cx, cy); 30 RGB split (dx, dy, zoom, mix, cx, cy);
// 31 ink (scale, salt, softening, cx, cy, 1 / reach, border); 32 honeycomb (cell width, row
// height, from the center, softening, border, 1 / half diagonal); 33 liquid (amplitude, scale,
// flow); 34 wind (dx, dy, band, spread, travel); 35 slices (vertical, count, spread); 36 star
// and heart (heart, points, star ratio, softening, cx, cy, 1 / reach, border); 37 smooth cut
// (flow grid width, height, motion followed, part of the transition where the motion explains
// nothing; in T, dx and dy of each point of the grid, then what it leaves unexplained, estimated
// on the processor); 40 dots (feather, cx, cy, cell, reach, spread, border, sweep, then the
// border color); 41 kaleidoscope (amount, mix, cx, cy, turn, half a segment, zoom); 42 drip
// (columns; in T, how far each one has fallen); 43 color phase (mix of red, green, blue,
// alpha); 38 lens flare (mix, light x, y, ghosts, burn, color of the core; in T, 6
// values per ghost: x, y, radius, color); 39 light rays (mix, light x, y, reach, threshold, gain,
// steps, color). Wipes with a border end with its premultiplied color (4 values). Motion blur
// continues in `smear` passes.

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

/// Value noise in [0, 1) (`transition::value_noise`); x, y ≥ 0.
fn value_noise(x: f32, y: f32, salt: u32) -> f32 {
    let xi = floor(x);
    let yi = floor(y);
    let ux = smooth01(x - xi);
    let uy = smooth01(y - yi);
    let ix = u32(xi);
    let iy = u32(yi);
    let h00 = f32(cell_noise(ix, iy, salt) >> 8u) / 16777216.0;
    let h10 = f32(cell_noise(ix + 1u, iy, salt) >> 8u) / 16777216.0;
    let h01 = f32(cell_noise(ix, iy + 1u, salt) >> 8u) / 16777216.0;
    let h11 = f32(cell_noise(ix + 1u, iy + 1u, salt) >> 8u) / 16777216.0;
    let top = h00 + (h10 - h00) * ux;
    let bottom = h01 + (h11 - h01) * ux;
    return top + (bottom - top) * uy;
}

/// Three octaves of value noise (`transition::fbm`).
fn fbm(x: f32, y: f32, salt: u32) -> f32 {
    return (value_noise(x, y, salt) + 0.5 * value_noise(2.0 * x + 5.3, 2.0 * y + 1.7, salt + 1u) + 0.25 * value_noise(4.0 * x + 11.1, 4.0 * y + 7.9, salt + 2u)) / 1.75;
}

/// Light added to `c`: each channel goes toward white by `k` (`transition::expose`).
fn expose(c: vec4<f32>, k: vec3<f32>) -> vec4<f32> {
    return vec4<f32>(c.rgb + k * (vec3<f32>(c.a) - c.rgb), c.a);
}

/// How much of a pixel centered at `v` lies between `lo` and `hi` (`transition::cover`).
fn cover(v: f32, lo: f32, hi: f32) -> f32 {
    return clamp(min(v - lo, hi - v) + 0.5, 0.0, 1.0);
}

/// A picture placed in 3D, its settings at `T[j]` (`transition::Card`).
fn card_pixel(j: u32, x: f32, y: f32, l: CardLight) -> vec4<f32> {
    let w = T[j + 13u] * x + T[j + 14u] * y + T[j + 15u];
    if (w <= 1e-6) { return vec4<f32>(0.0); }
    let px = (T[j + 7u] * x + T[j + 8u] * y + T[j + 9u]) / w;
    let py = (T[j + 10u] * x + T[j + 11u] * y + T[j + 12u]) / w;
    if (!(abs(px) < 1e6 && abs(py) < 1e6)) { return vec4<f32>(0.0); }
    var c: vec4<f32>;
    if (T[j] == 1.0) { c = sample_b(px, py); } else { c = sample_a(px, py); }
    var k = cover(px, T[j + 3u], T[j + 4u]) * cover(py, T[j + 5u], T[j + 6u]) * T[j + 2u];
    // The point of the card seen here.
    let o = vec3<f32>(T[j + 16u], T[j + 17u], T[j + 18u]);
    let u = vec3<f32>(T[j + 19u], T[j + 20u], T[j + 21u]);
    let v = vec3<f32>(T[j + 22u], T[j + 23u], T[j + 24u]);
    let q = o + (u * px + v * py);
    let fade = T[j + 28u];
    if (fade > 0.0) {
        let f = clamp(1.0 - (q.y - l.ground) / l.fade, 0.0, 1.0);
        k = k * fade * f * f;
    } else if (l.gloss > 0.0) {
        let g = l.gloss * glint(vec3<f32>(T[j + 25u], T[j + 26u], T[j + 27u]), q, l.eye, l.toward, l.shine);
        c = expose(c, vec3<f32>(g));
    }
    let s = T[j + 1u] * k;
    return vec4<f32>(c.rgb * s, c.a * k);
}

/// How far inside the dots pixel center (x, y) is, in cells (`DotsGeometry::edge`).
fn dots_edge(x: f32, y: f32) -> f32 {
    let f = pf(K + 2u);
    let cell = pf(K + 5u);
    let reach = pf(K + 6u);
    let spread = pf(K + 7u);
    let bw = pf(K + 8u);
    let sweep = pf(K + 9u);
    let u = (x - pf(K + 3u)) / cell;
    let v = (y - pf(K + 4u)) / cell;
    let gu = round_half_away(u);
    let gv = round_half_away(v);
    var best = -1e30;
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            let du = gu + f32(i);
            let dv = gv + f32(j);
            let near = min(sqrt(du * du + dv * dv) * cell / reach, 1.0);
            let local = clamp((sweep - spread * near) / (1.0 - spread), 0.0, 1.0);
            let radius = -(f + bw) / 2.0 + local * (0.7072 + f + bw);
            let d = sqrt((u - du) * (u - du) + (v - dv) * (v - dv));
            best = max(best, radius - d);
        }
    }
    return best;
}

/// Rounding like Rust's `f32::round` (halves away from zero; WGSL's `round` goes to even).
fn round_half_away(v: f32) -> f32 {
    return sign(v) * floor(abs(v) + 0.5);
}

/// Where a kaleidoscope reads the pictures for pixel center (x, y)
/// (`KaleidoscopeStage::source`).
fn kaleidoscope_source(x: f32, y: f32) -> vec2<f32> {
    let cx = pf(K + 4u);
    let cy = pf(K + 5u);
    let half = pf(K + 7u);
    let dx = x - cx;
    let dy = y - cy;
    let r = sqrt(dx * dx + dy * dy) * pf(K + 8u);
    let w = 2.0 * half;
    let t = atan2(dy, dx) + pf(K + 6u);
    var a = t - w * floor(t / w);
    if (a > half) { a = w - a; }
    let angle = a - half / 2.0 - 1.5707964;
    return vec2<f32>(cx + r * cos(angle), cy + r * sin(angle));
}

/// The light of a lens flare at pixel center (x, y), per channel (`FlareStage::light`): the light
/// at (sx, sy), n ghosts in T (x, y, radius, color), the tint of the core.
fn flare_light(x: f32, y: f32, hf: f32, sx: f32, sy: f32, n: u32, tint: vec3<f32>) -> vec3<f32> {
    let dx = (x - sx) / hf;
    let dy = (y - sy) / hf;
    let r = sqrt(dx * dx + dy * dy);
    let core = 4.0 * exp(-(r / 0.04) * (r / 0.04));
    let halo = 0.9 * exp(-(r / 0.3) * (r / 0.3));
    let ring = 0.2 * exp(-((r - 0.35) / 0.015) * ((r - 0.35) / 0.015));
    let streak = 1.5 * exp(-(dy / 0.006) * (dy / 0.006)) * exp(-abs(dx) / 0.7);
    var k = tint * (core + halo + ring + streak);
    for (var g = 0u; g < n; g++) {
        let j = 6u * g;
        let gx = x - T[j];
        let gy = y - T[j + 1u];
        let d = sqrt(gx * gx + gy * gy);
        let e = clamp((T[j + 2u] - d) / (0.35 * T[j + 2u]), 0.0, 1.0);
        k = k + vec3<f32>(T[j + 3u], T[j + 4u], T[j + 5u]) * (e * e * (3.0 - 2.0 * e));
    }
    return k;
}

/// The light of the 3D transitions (`transition::Light`).
struct CardLight {
    gloss: f32,
    ground: f32,
    eye: f32,
    fade: f32,
    toward: vec3<f32>,
    shine: f32,
}

/// The glint at point `q` of a face of normal `n` (`transition::glint`).
fn glint(n: vec3<f32>, q: vec3<f32>, eye: f32, toward: vec3<f32>, shine: f32) -> f32 {
    let v = normalize(vec3<f32>(-q.x, -q.y, -eye - q.z));
    var m = n;
    if (dot(m, v) < 0.0) { m = -m; }
    let h = normalize(toward + v);
    return pow(max(dot(m, h), 0.0), shine);
}

/// The back of a page: its picture seen through white paper (`transition::paper_back`).
fn paper_back(c: vec4<f32>, shade: f32) -> vec4<f32> {
    return vec4<f32>((c.rgb * 0.35 + vec3<f32>(0.6 * c.a)) * shade, c.a);
}

/// The point of a curling page that lay at `u` along the motion (dx, dy) before it lifted.
fn curl_page(x: f32, y: f32, s: f32, u: f32, dx: f32, dy: f32) -> vec4<f32> {
    return sample_a(x + (u - s) * dx, y + (u - s) * dy);
}

/// When a tile starts, from 0 to 1 (`transition::TileGrid::start`).
fn tile_start(order: u32, tx: u32, ty: u32, cols: u32, rows: u32) -> f32 {
    if (order == 0u) { return f32(cell_noise(tx, ty, 0x2c1b3c6du) >> 8u) / 16777216.0; }
    if (order == 1u) { return f32(tx + ty) / f32(max(cols + rows, 3u) - 2u); }
    let u = f32(tx) + 0.5 - f32(cols) / 2.0;
    let v = f32(ty) + 0.5 - f32(rows) / 2.0;
    let fu = f32(cols) / 2.0;
    let fv = f32(rows) / 2.0;
    return min(sqrt(u * u + v * v) / sqrt(fu * fu + fv * fv), 1.0);
}

/// The optical flow (`fw × fh` points of (dx, dy) in T) at a point of its grid, bilinear, the
/// edges extended (`Flow::at`: the same operations, in the same order).
fn flow_at(gx0: f32, gy0: f32, fw: u32, fh: u32) -> vec2<f32> {
    let gx = clamp(gx0, 0.0, f32(fw - 1u));
    let gy = clamp(gy0, 0.0, f32(fh - 1u));
    let x0 = u32(floor(gx));
    let y0 = u32(floor(gy));
    let x1 = min(x0 + 1u, fw - 1u);
    let y1 = min(y0 + 1u, fh - 1u);
    let tx = gx - f32(x0);
    let ty = gy - f32(y0);
    let i00 = 2u * (y0 * fw + x0);
    let i10 = 2u * (y0 * fw + x1);
    let i01 = 2u * (y1 * fw + x0);
    let i11 = 2u * (y1 * fw + x1);
    let top = vec2<f32>(T[i00] * (1.0 - tx) + T[i10] * tx, T[i00 + 1u] * (1.0 - tx) + T[i10 + 1u] * tx);
    let bottom = vec2<f32>(T[i01] * (1.0 - tx) + T[i11] * tx, T[i01 + 1u] * (1.0 - tx) + T[i11 + 1u] * tx);
    return vec2<f32>(top.x * (1.0 - ty) + bottom.x * ty, top.y * (1.0 - ty) + bottom.y * ty);
}

/// Smooth cut: what the motion leaves unexplained, at a point of the flow grid (`Flow::miss_at`);
/// stored in T after the flow.
fn miss_at(gx0: f32, gy0: f32, fw: u32, fh: u32) -> f32 {
    let gx = clamp(gx0, 0.0, f32(fw - 1u));
    let gy = clamp(gy0, 0.0, f32(fh - 1u));
    let x0 = u32(floor(gx));
    let y0 = u32(floor(gy));
    let x1 = min(x0 + 1u, fw - 1u);
    let y1 = min(y0 + 1u, fh - 1u);
    let tx = gx - f32(x0);
    let ty = gy - f32(y0);
    let base = 2u * fw * fh;
    let top = T[base + y0 * fw + x0] * (1.0 - tx) + T[base + y0 * fw + x1] * tx;
    let bottom = T[base + y1 * fw + x0] * (1.0 - tx) + T[base + y1 * fw + x1] * tx;
    return top * (1.0 - ty) + bottom * ty;
}

/// Smooth cut: motion in pixels of the point seen at (x, y) at instant p, looked up where it was
/// halfway (`transition::Morph::motion`).
fn morph_motion(x: f32, y: f32, p: f32, fw: u32, fh: u32, sx: f32, sy: f32, k: f32) -> vec2<f32> {
    var g = flow_at(x / sx - 0.5, y / sy - 0.5, fw, fh);
    var f = vec2<f32>(g.x * sx * k, g.y * sy * k);
    for (var n = 0; n < 2; n++) {
        g = flow_at((x - (p - 0.5) * f.x) / sx - 0.5, (y - (p - 0.5) * f.y) / sy - 0.5, fw, fh);
        f = vec2<f32>(g.x * sx * k, g.y * sy * k);
    }
    return f;
}

/// `a` and `b` each moved to instant p and dissolved, sooner over where the motion leaves something
/// unexplained (`transition::Morph::pixel`, `Morph::weight`).
fn morph_pixel(x: f32, y: f32, p: f32, fw: u32, fh: u32, sx: f32, sy: f32, k: f32, sharp: f32) -> vec4<f32> {
    let f = morph_motion(x, y, p, fw, fh, sx, sy, k);
    let miss = miss_at((x - (p - 0.5) * f.x) / sx - 0.5, (y - (p - 0.5) * f.y) / sy - 0.5, fw, fh) * k;
    let q = clamp((p - 0.5) / sharp + 0.5, 0.0, 1.0);
    let m = clamp(p, 0.0, 1.0);
    let weight = m + (q * q * (3.0 - 2.0 * q) - m) * miss;
    return lerp4(sample_a_mirror(x - p * f.x, y - p * f.y), sample_b_mirror(x + (1.0 - p) * f.x, y + (1.0 - p) * f.y), weight);
}

/// Bilinear sampling where the edges of the picture go on beyond it (`between::sample_edge`).
fn sample_a_edge(x: f32, y: f32) -> vec4<f32> {
    let fx = clamp(x - 0.5, -1.0, f32(a_w()));
    let fy = clamp(y - 0.5, -1.0, f32(a_h()));
    let x0 = floor(fx);
    let y0 = floor(fy);
    let ix = i32(x0);
    let iy = i32(y0);
    let top = lerp4(get_a_clamped(ix, iy), get_a_clamped(ix + 1, iy), fx - x0);
    let bottom = lerp4(get_a_clamped(ix, iy + 1), get_a_clamped(ix + 1, iy + 1), fx - x0);
    return lerp4(top, bottom, fy - y0);
}

fn sample_b_edge(x: f32, y: f32) -> vec4<f32> {
    let fx = clamp(x - 0.5, -1.0, f32(b_w()));
    let fy = clamp(y - 0.5, -1.0, f32(b_h()));
    let x0 = floor(fx);
    let y0 = floor(fy);
    let ix = i32(x0);
    let iy = i32(y0);
    let top = lerp4(get_b_clamped(ix, iy), get_b_clamped(ix + 1, iy), fx - x0);
    let bottom = lerp4(get_b_clamped(ix, iy + 1), get_b_clamped(ix + 1, iy + 1), fx - x0);
    return lerp4(top, bottom, fy - y0);
}

/// The frame between two others whose points come from where the table says (`between::Ways::picture`): for
/// each place, across and down in a, across and down in b, how much of a.
/// K: places in a line and lines of them, how many the picture covers across and down.
@compute @workgroup_size(16, 16)
fn between(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let gw = pu(K);
    let gh = pu(K + 1u);
    let sx = f32(out_w()) / pf(K + 2u);
    let sy = f32(out_h()) / pf(K + 3u);
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let gx = clamp(x / sx - 0.5, 0.0, f32(gw - 1u));
    let gy = clamp(y / sy - 0.5, 0.0, f32(gh - 1u));
    let x0 = u32(floor(gx));
    let y0 = u32(floor(gy));
    let x1 = min(x0 + 1u, gw - 1u);
    let y1 = min(y0 + 1u, gh - 1u);
    let tx = gx - f32(x0);
    let ty = gy - f32(y0);
    var way = array<f32, 5>();
    for (var k = 0u; k < 5u; k++) {
        let top = T[(y0 * gw + x0) * 5u + k] * (1.0 - tx) + T[(y0 * gw + x1) * 5u + k] * tx;
        let bottom = T[(y1 * gw + x0) * 5u + k] * (1.0 - tx) + T[(y1 * gw + x1) * 5u + k] * tx;
        way[k] = top * (1.0 - ty) + bottom * ty;
    }
    let first = sample_a_edge(x + way[0] * sx, y + way[1] * sy);
    let second = sample_b_edge(x + way[2] * sx, y + way[3] * sy);
    img_out[id.y * out_w() + id.x] = lerp4(second, first, way[4]);
}

/// Motion blur between two neighboring frames (`exposure::expose`): the average of the positions
/// along their optical flow (table), both in linear light, back on the display curve.
/// K: from, to, positions, flow width and height, `MISS_SHARP`.
@compute @workgroup_size(16, 16)
fn motion_trail(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let taps = pu(K + 2u);
    let fw = pu(K + 3u);
    let fh = pu(K + 4u);
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let sx = f32(out_w()) / f32(fw);
    let sy = f32(out_h()) / f32(fh);
    var acc = vec4<f32>(0.0);
    for (var k = 0u; k < taps; k++) {
        let u = (f32(k) + 0.5) / f32(taps);
        acc = acc + morph_pixel(x, y, pf(K) + (pf(K + 1u) - pf(K)) * u, fw, fh, sx, sy, 1.0, pf(K + 5u));
    }
    let p = acc * (1.0 / f32(taps));
    let i = id.y * out_w() + id.x;
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    img_out[i] = premul(vec3<f32>(display_encode(c.r), display_encode(c.g), display_encode(c.b)), p.a);
}

/// The disk of radius 0.495 around (cx, cy), seen from the origin (`transition::disk_gauge`).
fn disk_gauge(x: f32, y: f32, cx: f32, cy: f32) -> f32 {
    let qc = x * cx + y * cy;
    return (sqrt(qc * qc + 0.120025 * (x * x + y * y)) - qc) / 0.120025;
}

/// Star (0) or heart: distance from the center in the unit of the shape (`transition::shape_gauge`).
fn shape_gauge(shape: u32, points: f32, ratio: f32, u: f32, v: f32) -> f32 {
    if (shape == 0u) {
        let sector = 6.2831855 / points;
        let th = atan2(u, -v);
        let ph = th - sector * floor(th / sector);
        let fold = sector / 2.0 - abs(ph - sector / 2.0);
        return sqrt(u * u + v * v) * (cos(fold) + sin(fold) * ratio);
    }
    let x = u;
    let y = -v;
    let diamond = max(max(x - y, -x - y), max(2.5 * (x + y), 2.5 * (y - x)));
    return min(diamond, min(disk_gauge(x, y, 0.35, 0.05), disk_gauge(x, y, -0.35, 0.05)));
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
            let amp = pf(K + 10u);
            let aspect = wf / hf;
            let reach = 0.5 * (abs(cs) * aspect + abs(sn)) + amp;
            let f = max(pf(K + 4u), 1e-4);
            let bw = pf(K + 5u);
            let edge = -reach - (f + bw) / 2.0 + p * (2.0 * reach + f + bw);
            let u = (x / wf - 0.5) * aspect;
            let v = y / hf - 0.5;
            let wave = amp * sin(6.2831855 * pf(K + 11u) * (v * cs - u * sn) + pf(K + 12u));
            r = wipe_pixel(i, edge - (u * cs + v * sn) + wave, f, bw, p4(K + 6u));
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
            var turn = t - floor(t);
            let blades = pf(K + 11u);
            if (blades > 1.0) { turn = turn * blades - floor(turn * blades); }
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
        case 22u: {
            let n = pu(K + 2u);
            let lay = pu(K + 3u) == 1u;
            let l = CardLight(pf(K + 6u), pf(K + 7u), pf(K + 8u), pf(K + 9u), vec3<f32>(pf(K + 10u), pf(K + 11u), pf(K + 12u)), pf(K + 13u));
            // The reflections lie under the cards.
            var acc = vec4<f32>(0.0);
            var mirror = vec4<f32>(0.0);
            for (var k = 0u; k < n; k++) {
                let c = card_pixel(29u * k, x, y, l);
                if (T[29u * k + 28u] > 0.0) {
                    if (lay) { mirror = over(c, mirror); } else { mirror = mirror + c; }
                } else {
                    if (lay) { acc = over(c, acc); } else { acc = acc + c; }
                }
            }
            acc = over(acc, mirror);
            let back = pu(K + 4u);
            if (back == 1u) { acc = over(acc, img_a[i] * pf(K + 5u)); } else if (back == 2u) { acc = over(acc, img_b[i] * pf(K + 5u)); }
            r = acc;
        }
        case 23u: {
            let dx = pf(K + 2u);
            let dy = pf(K + 3u);
            let c = pf(K + 4u);
            let rr = pf(K + 5u);
            let s = (x - wf / 2.0) * dx + (y - hf / 2.0) * dy;
            if (s >= c) {
                r = over(paper_back(curl_page(x, y, s, 2.0 * c - 3.1415927 * rr - s, dx, dy), 1.0), img_a[i]);
            } else {
                let k = 1.0 - 0.5 * pf(K + 6u) * exp(-max(c - rr - s, 0.0) / (0.5 * rr));
                let under = img_b[i];
                var o = vec4<f32>(under.rgb * k, under.a);
                let cov = clamp(s - (c - rr) + 0.5, 0.0, 1.0);
                if (cov > 0.0) {
                    let t = asin(min((c - s) / rr, 1.0));
                    let front = curl_page(x, y, s, c - rr * t, dx, dy);
                    let kf = (0.6 + 0.4 * cos(t)) * cov;
                    o = over(vec4<f32>(front.rgb * kf, front.a * cov), o);
                    let t2 = 3.1415927 - t;
                    o = over(paper_back(curl_page(x, y, s, c - rr * t2, dx, dy), 0.6 - 0.4 * cos(t2)) * cov, o);
                }
                r = o;
            }
        }
        case 24u: {
            let cell = max(pu(K + 2u), 1u);
            let tx = id.x / cell;
            let ty = id.y / cell;
            let q = clamp((p - tile_start(pu(K + 4u), tx, ty, pu(K + 5u), pu(K + 6u)) * (1.0 - 0.4)) / 0.4, 0.0, 1.0);
            let fc = f32(cell);
            let hw = fc / 2.0;
            let cx = (f32(tx) + 0.5) * fc;
            let cy = (f32(ty) + 0.5) * fc;
            if (pu(K + 3u) == 1u) {
                // In perspective from its own camera, TILE_CAMERA = 2 tiles away.
                let th = 3.1415927 * smooth01(q);
                let s = sin(th);
                let k = cos(th);
                let ak = abs(k);
                let d = 2.0 * fc;
                let u = x - cx;
                let v = y - cy;
                let den = k * d - u * s;
                r = vec4<f32>(0.0);
                if (abs(den) >= 1e-6) {
                    let xs = u * (d + hw * s) / den;
                    let depth = d + hw * s + clamp(xs, -hw, hw) * s;
                    let ys = v * depth / d;
                    let e1 = -hw * k;
                    let e2 = hw * k * d / (d + 2.0 * hw * s);
                    let yh = hw * d / depth;
                    let cov = cover(u, min(e1, e2), max(e1, e2)) * cover(v, -yh, yh) * clamp(ak * fc, 0.0, 1.0);
                    if (cov > 0.0) {
                        var c: vec4<f32>;
                        if (k >= 0.0) { c = sample_a(cx + xs, cy + ys); } else { c = sample_b(cx - xs, cy + ys); }
                        let sh = (0.55 + 0.45 * ak) * cov;
                        r = vec4<f32>(c.rgb * sh, c.a * cov);
                    }
                }
            } else {
                let k = 1.0 - smooth01(q);
                let cov = clamp(hw * k - abs(x - cx) + 0.5, 0.0, 1.0) * clamp(hw * k - abs(y - cy) + 0.5, 0.0, 1.0) * clamp(k * fc, 0.0, 1.0);
                if (cov <= 0.0) { r = img_b[i]; } else { r = lerp4(img_b[i], sample_a(cx + (x - cx) / k, cy + (y - cy) / k), cov); }
            }
        }
        case 25u: {
            let gain = pf(K + 3u);
            var light = vec3<f32>(0.0);
            for (var j = 0u; j < 3u; j++) {
                let o = K + 4u + 6u * j;
                let dx = x - pf(o);
                let dy = y - pf(o + 1u);
                light = light + p3(o + 3u) * exp(-(dx * dx + dy * dy) * pf(o + 2u));
            }
            r = expose(lerp4(img_a[i], img_b[i], pf(K + 2u)), vec3<f32>(1.0) - exp(-gain * light));
        }
        case 26u: {
            let scale = pf(K + 5u);
            let d = pf(K + 2u) - fbm(x / hf * scale, y / hf * scale, pu(K + 6u));
            let glow_w = pf(K + 3u);
            let m = smooth01(clamp(d / 0.3 + 0.5, 0.0, 1.0));
            let glow = exp(-(d / 0.15) * (d / 0.15)) * glow_w;
            let hot = exp(-(d / 0.05) * (d / 0.05)) * glow_w;
            let tint = p3(K + 7u) * (2.0 * glow + 0.5 * glow_w) + vec3<f32>(1.5 * hot);
            r = expose(lerp4(img_a[i], img_b[i], m), vec3<f32>(1.0) - exp(-pf(K + 4u) * tint));
        }
        case 27u: {
            let aspect = wf / hf;
            let u = (x / wf - 0.5) * aspect;
            let v = y / hf - 0.5;
            let s = pf(K + 4u) - (u * pf(K + 3u) + v * pf(K + 2u));
            let width = pf(K + 5u);
            let m = smooth01(clamp(s / pf(K + 6u) + 0.5, 0.0, 1.0));
            let glow = exp(-(s / width) * (s / width)) * pf(K + 7u);
            r = expose(lerp4(img_a[i], img_b[i], m), vec3<f32>(1.0) - exp(-pf(K + 8u) * 2.0 * glow * p3(K + 9u)));
        }
        case 28u: {
            let m = pf(K + 2u);
            var ca = vec4<f32>(0.0);
            var cb = vec4<f32>(0.0);
            if (m < 1.0) { ca = sample_a_mirror(pf(K + 3u) * x + pf(K + 4u) * y + pf(K + 7u), pf(K + 5u) * x + pf(K + 6u) * y + pf(K + 8u)); }
            if (m > 0.0) { cb = sample_b_mirror(pf(K + 9u) * x + pf(K + 10u) * y + pf(K + 13u), pf(K + 11u) * x + pf(K + 12u) * y + pf(K + 14u)); }
            r = lerp4(ca, cb, m);
        }
        case 29u: {
            let cx = pf(K + 6u);
            let cy = pf(K + 7u);
            let u = x - cx;
            let v = y - cy;
            let q = min(sqrt(u * u + v * v) / pf(K + 4u), 1.0);
            let t = 1.0 - q;
            let angle = pf(K + 2u) * t * t;
            let sn = sin(angle);
            let cs = cos(angle);
            let g = 1.0 - pf(K + 3u) * (1.0 - q * q);
            let sx = cx + g * (u * cs - v * sn);
            let sy = cy + g * (u * sn + v * cs);
            r = lerp4(sample_a_mirror(sx, sy), sample_b_mirror(sx, sy), pf(K + 5u));
        }
        case 30u: {
            let dx = pf(K + 2u);
            let dy = pf(K + 3u);
            let zoom = pf(K + 4u);
            let cx = pf(K + 6u);
            let cy = pf(K + 7u);
            let rx = cx + (x - cx) * (1.0 + zoom) + dx;
            let ry = cy + (y - cy) * (1.0 + zoom) + dy;
            let bx = cx + (x - cx) * (1.0 - zoom) - dx;
            let by = cy + (y - cy) * (1.0 - zoom) - dy;
            let ca = sample_a_mirror(x, y);
            let cb = sample_b_mirror(x, y);
            let sa = vec4<f32>(sample_a_mirror(rx, ry).r, ca.g, sample_a_mirror(bx, by).b, ca.a);
            let sb = vec4<f32>(sample_b_mirror(rx, ry).r, cb.g, sample_b_mirror(bx, by).b, cb.a);
            r = lerp4(sa, sb, pf(K + 5u));
        }
        case 31u: {
            let scale = pf(K + 2u);
            let f = max(pf(K + 4u), 1e-4);
            let u = x - pf(K + 5u);
            let v = y - pf(K + 6u);
            let t = 0.6 * sqrt(u * u + v * v) * pf(K + 7u) + 0.4 * fbm(x / hf * scale, y / hf * scale, pu(K + 3u));
            let bw = pf(K + 8u);
            r = wipe_pixel(i, edge_at(p, f, bw) - t, f, bw, p4(K + 9u));
        }
        case 32u: {
            // The nearest center of a triangular grid, in whole pixels (`transition::HexGrid`).
            let dx = i32(max(pu(K + 2u), 2u));
            let dy = i32(max(pu(K + 3u), 1u));
            let ix = i32(id.x);
            let iy = i32(id.y);
            let r0 = iy / dy;
            var best = 2147483647;
            var bc = 0;
            var br = 0;
            var bx = 0;
            var by = 0;
            for (var rw = r0; rw <= r0 + 1; rw++) {
                let shift = (rw & 1) * dx / 2;
                let c0 = (ix - shift + dx) / dx - 1;
                for (var cl = c0; cl <= c0 + 1; cl++) {
                    let hx = cl * dx + shift;
                    let hy = rw * dy;
                    let d2 = (ix - hx) * (ix - hx) + (iy - hy) * (iy - hy);
                    if (d2 < best) {
                        best = d2;
                        bc = cl;
                        br = rw;
                        bx = hx;
                        by = hy;
                    }
                }
            }
            var t: f32;
            if (pu(K + 4u) == 1u) {
                let cu = f32(bx) - wf / 2.0;
                let cv = f32(by) - hf / 2.0;
                t = min(sqrt(cu * cu + cv * cv) * pf(K + 7u), 1.0);
            } else {
                t = f32(cell_noise(u32(bc), u32(br), 0x68e31da4u) >> 8u) / 16777216.0;
            }
            let u = f32(ix - bx);
            let v = f32(iy - by);
            let fx = f32(dx);
            let fy = f32(dy);
            let nn = (fx * fx / 4.0 + fy * fy) / 2.0;
            let d = max(2.0 * abs(u) / fx, max(abs(u * fx / 2.0 + v * fy), abs(u * fx / 2.0 - v * fy)) / nn);
            let q = clamp((p - t * (1.0 - 0.35)) / 0.35, 0.0, 1.0);
            let f = max(pf(K + 5u), 1e-4);
            let bw = pf(K + 6u);
            r = wipe_pixel(i, edge_at(q, f, bw) - d, f, bw, p4(K + 8u));
        }
        case 33u: {
            let amp = pf(K + 2u);
            let scale = pf(K + 3u);
            let flow = pf(K + 4u);
            let nx = x / hf * scale;
            let ny = y / hf * scale;
            let sx = x + (value_noise(nx + flow, ny, 21u) - 0.5) * 2.0 * amp;
            let sy = y + (value_noise(nx, ny + flow, 22u) - 0.5) * 2.0 * amp;
            let t = fbm(nx * 0.8, ny * 0.8, 40u);
            r = lerp4(sample_a_mirror(sx, sy), sample_b_mirror(sx, sy), smooth01(clamp((p * 1.35 - t) / 0.35, 0.0, 1.0)));
        }
        case 34u: {
            let dx = pf(K + 2u);
            let dy = pf(K + 3u);
            let band = max(pu(K + 4u), 1u);
            let spread = pf(K + 5u);
            var idx = id.y / band;
            if (dx == 0.0) { idx = id.x / band; }
            let delay = spread * (f32(cell_noise(idx, 0u, 0x3c6ef372u) >> 8u) / 16777216.0);
            let q = clamp((p - delay) / (1.0 - spread), 0.0, 1.0);
            let shift = pf(K + 6u) * q * q;
            var acc = vec4<f32>(0.0);
            var cov = 0.0;
            // WIND_TAPS = 16 samples along a streak of at most 4 % of the height.
            let trail = min(0.36 * shift, 0.04 * hf);
            for (var k = 0u; k < 16u; k++) {
                let o = shift - trail * f32(k) / 15.0;
                let sx = x - dx * o;
                let sy = y - dy * o;
                acc = acc + sample_a_mirror(sx, sy);
                if (dx == 0.0) { cov = cov + cover(sy, 0.0, hf); } else { cov = cov + cover(sx, 0.0, wf); }
            }
            let n = 1.0 / 16.0;
            r = lerp4(img_b[i], acc * n, cov * n * (1.0 - q));
        }
        case 35u: {
            let vertical = pu(K + 2u) == 1u;
            let count = max(pu(K + 3u), 1u);
            let spread = pf(K + 4u);
            var k = (id.y * count) / out_h();
            if (vertical) { k = (id.x * count) / out_w(); }
            var side = 1.0;
            if (k % 2u == 1u) { side = -1.0; }
            let delay = spread * f32(k) / f32(max(count, 2u) - 1u);
            let q = clamp((p - delay) / (1.0 - spread), 0.0, 1.0);
            let e = 1.0 - (1.0 - q) * (1.0 - q) * (1.0 - q);
            if (vertical) {
                let sy = y + (1.0 - e) * hf * side;
                r = lerp4(img_a[i], sample_b_mirror(x, sy), cover(sy, 0.0, hf));
            } else {
                let sx = x + (1.0 - e) * wf * side;
                r = lerp4(img_a[i], sample_b_mirror(sx, y), cover(sx, 0.0, wf));
            }
        }
        case 36u: {
            let f = max(pf(K + 5u), 1e-4);
            let d = shape_gauge(pu(K + 2u), pf(K + 3u), pf(K + 4u), x - pf(K + 6u), y - pf(K + 7u)) * pf(K + 8u);
            let bw = pf(K + 9u);
            r = wipe_pixel(i, edge_at(p, f, bw) - d, f, bw, p4(K + 10u));
        }
        case 37u: {
            let fw = pu(K + 2u);
            let fh = pu(K + 3u);
            let sx = wf / f32(fw);
            let sy = hf / f32(fh);
            let k = pf(K + 4u);
            r = morph_pixel(x, y, p, fw, fh, sx, sy, k, pf(K + 5u));
        }
        case 40u: {
            r = wipe_pixel(i, dots_edge(x, y), pf(K + 2u), pf(K + 8u), p4(K + 10u));
        }
        case 41u: {
            let k = pf(K + 2u);
            let m = pf(K + 3u);
            let direct = lerp4(img_a[i], img_b[i], m);
            if (k <= 0.0) {
                r = direct;
            } else {
                let s = kaleidoscope_source(x, y);
                r = lerp4(direct, lerp4(sample_a_mirror(s.x, s.y), sample_b_mirror(s.x, s.y), m), k);
            }
        }
        case 42u: {
            let n = pu(K + 2u);
            let column = min(u32(floor(x / wf * f32(n))), max(n, 1u) - 1u);
            let drop = T[column];
            let cover = clamp(y + 0.5 - drop, 0.0, 1.0);
            if (cover <= 0.0) {
                r = img_b[i];
            } else {
                let c = sample_a(x, max(y - drop, 0.5));
                if (cover >= 1.0) { r = c; } else { r = lerp4(img_b[i], c, cover); }
            }
        }
        case 43u: {
            let a = img_a[i];
            r = a + (img_b[i] - a) * p4(K + 2u);
        }
        case 38u: {
            let dx = (x - pf(K + 3u)) / hf;
            let dy = (y - pf(K + 4u)) / hf;
            let k = pf(K + 5u) * (0.4 + exp(-(dx * dx + dy * dy) / 0.49));
            r = expose(lerp4(img_a[i], img_b[i], pf(K + 2u)), vec3<f32>(1.0) - exp(-k * p3(K + 6u)));
        }
        case 39u: {
            let m = pf(K + 2u);
            let sx = pf(K + 3u);
            let sy = pf(K + 4u);
            let reach = pf(K + 5u);
            let threshold = pf(K + 6u);
            let steps = pu(K + 8u);
            var acc = 0.0;
            for (var j = 0u; j < steps; j++) {
                let t = reach * f32(j) / f32(steps);
                let qx = x + (sx - x) * t;
                let qy = y + (sy - y) * t;
                let c = lerp4(sample_a(qx, qy), sample_b(qx, qy), m);
                acc = acc + max(dot(c.rgb, vec3<f32>(0.2126, 0.7152, 0.0722)) - threshold, 0.0) * (1.0 - f32(j) / f32(steps));
            }
            let rays = acc * pf(K + 7u);
            r = expose(lerp4(img_a[i], img_b[i], m), vec3<f32>(1.0) - exp(-rays * p3(K + 9u)));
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

/// `time::echo_step`: the echo `img_b` added to the accumulated picture `img_a` with weight K,
/// mode K+1 (0 blend, 1 screen, 2 behind).
@compute @workgroup_size(16, 16)
fn echo_acc(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let a = img_a[i];
    let p = img_b[i] * pf(K);
    let mode = pu(K + 1u);
    if (mode == 1u) {
        img_out[i] = a + p * (vec4<f32>(1.0) - a);
    } else if (mode == 2u) {
        img_out[i] = a + p * (1.0 - a.a);
    } else {
        img_out[i] = a + p;
    }
}

/// `time::echo_end`: K the sum of the weights, K+1 the mode.
@compute @workgroup_size(16, 16)
fn echo_end(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (pu(K + 1u) == 0u) {
        img_out[i] = p * (1.0 / max(pf(K), 1e-6));
    } else {
        img_out[i] = p;
    }
}

/// `time::flash`: toward the color K..K+4 (straight) by K+4, within the picture's alpha.
@compute @workgroup_size(16, 16)
fn fx_flash(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let s = img_a[i];
    let c = p4(K);
    let k = pf(K + 4u) * c.a;
    img_out[i] = vec4<f32>(s.rgb + (c.rgb * s.a - s.rgb) * k, s.a);
}

/// `keying::LightWrap`, its plane: the colors beneath the layer (`img_b`), the picture's alpha.
@compute @workgroup_size(16, 16)
fn fx_wrap_plane(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = vec4<f32>(img_b[i].rgb, img_a[i].a);
}

/// `keying::wrap`: the picture lit at its edges by the blurred plane `img_b`.
/// K: strength, light only (1) or light and shadow (0).
@compute @workgroup_size(16, 16)
fn fx_wrap(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let s = img_a[i];
    if (s.a <= 0.0) { img_out[i] = s; return; }
    let b = img_b[i];
    let w = clamp(2.0 * pf(K) * (1.0 - b.a), 0.0, 1.0);
    if (pf(K + 1u) > 0.5) {
        img_out[i] = vec4<f32>(s.rgb + w * b.rgb * (vec3<f32>(s.a) - s.rgb), s.a);
    } else {
        img_out[i] = vec4<f32>(s.rgb + w * (s.a * b.rgb - s.rgb), s.a);
    }
}

// --- Creative color (`creative`) -------------------------------------------------------------

fn wrap6(x: f32) -> f32 { return x - 6.0 * floor(x / 6.0); }

/// Hue (0..6) and chroma of a color (`creative::hue_chroma`).
fn hue_chroma(c: vec3<f32>) -> vec2<f32> {
    let d = max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b);
    if (d <= 1e-6) { return vec2<f32>(0.0, max(d, 0.0)); }
    var h: f32;
    if (c.r >= c.g && c.r >= c.b) {
        h = wrap6((c.g - c.b) / d);
    } else if (c.g >= c.b) {
        h = (c.b - c.r) / d + 2.0;
    } else {
        h = (c.r - c.g) / d + 4.0;
    }
    return vec2<f32>(h, d);
}

/// The color of hue `h` (0..6), saturation `s` and value `v` (`creative::from_hsv`).
fn from_hsv(h: f32, s: f32, v: f32) -> vec3<f32> {
    let k = vec3<f32>(wrap6(5.0 + h), wrap6(3.0 + h), wrap6(1.0 + h));
    return v - v * s * clamp(min(k, 4.0 - k), vec3<f32>(0.0), vec3<f32>(1.0));
}

/// How much a color is of the hue `key` (`creative::hue_match`).
fn hue_match(h: f32, chroma: f32, key: f32, tolerance: f32, softness: f32) -> f32 {
    var d = abs(h - key);
    d = min(d, 6.0 - d);
    var near = 0.0;
    if (softness > 1e-6) {
        near = 1.0 - smooth01(clamp((d - tolerance) / softness, 0.0, 1.0));
    } else if (d <= tolerance) {
        near = 1.0;
    }
    return near * smooth01(clamp((chroma - 0.02) / 0.08, 0.0, 1.0));
}

/// Gradient map (`creative::gradient_map`). K: number of stops, reversed; T: the stops (rgb).
@compute @workgroup_size(16, 16)
fn fx_gradient_map(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let n = pu(K) - 1u;
    var l = clamp(luma709(straight(p)), 0.0, 1.0);
    if (pf(K + 1u) > 0.5) { l = 1.0 - l; }
    let s = l * f32(n);
    let j = min(u32(floor(s)), n - 1u);
    let t = s - f32(j);
    let a = vec3<f32>(T[3u * j], T[3u * j + 1u], T[3u * j + 2u]);
    let b = vec3<f32>(T[3u * j + 3u], T[3u * j + 4u], T[3u * j + 5u]);
    img_out[i] = premul(a + (b - a) * t, p.a);
}

/// One color kept, the rest gray (`creative::keep_color`). K: hue, tolerance, softness,
/// desaturation, inverted.
@compute @workgroup_size(16, 16)
fn fx_keep_color(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let hc = hue_chroma(c);
    let w = hue_match(hc.x, hc.y, pf(K), pf(K + 1u), pf(K + 2u));
    var keep = w;
    if (pf(K + 4u) > 0.5) { keep = 1.0 - w; }
    let k = pf(K + 3u) * (1.0 - keep);
    let l = luma709(c);
    img_out[i] = premul(c + (vec3<f32>(l) - c) * k, p.a);
}

fn hsv_saturation(c: vec3<f32>) -> f32 {
    let mx = max(max(c.r, c.g), c.b);
    if (mx > 1e-6) { return (mx - min(min(c.r, c.g), c.b)) / mx; }
    return 0.0;
}

/// One color changed into another (`creative::change_color`). K: hue, tolerance, softness, new
/// hue, saturation ratio.
@compute @workgroup_size(16, 16)
fn fx_change_color(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let hc = hue_chroma(c);
    let w = hue_match(hc.x, hc.y, pf(K), pf(K + 1u), pf(K + 2u));
    if (w <= 0.0) { img_out[i] = premul(c, p.a); return; }
    let off = wrap6(hc.x - pf(K) + 3.0) - 3.0;
    let n = from_hsv(wrap6(pf(K + 3u) + off * 0.35), min(hsv_saturation(c) * pf(K + 4u), 1.0), max(max(c.r, c.g), c.b));
    img_out[i] = premul(c + (n - c) * w, p.a);
}

/// A channel through the levels, if `on` (`creative::levels`).
fn level(v: f32, on: f32) -> f32 {
    if (on < 0.5) { return v; }
    let x = clamp((v - pf(K)) / pf(K + 1u), 0.0, 1.0);
    var y = 0.0;
    if (x > 0.0) { y = pow(x, pf(K + 2u)); }
    return pf(K + 3u) + pf(K + 4u) * y;
}

/// Levels (`creative::levels`). K: input black and range, 1 / gamma, output black and range,
/// channels changed (3).
@compute @workgroup_size(16, 16)
fn fx_levels(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    img_out[i] = premul(vec3<f32>(level(c.r, pf(K + 5u)), level(c.g, pf(K + 6u)), level(c.b, pf(K + 7u))), p.a);
}

// --- Enhance (`enhance`) ---------------------------------------------------------------------

/// The plane to smooth (`enhance::plane`). K: mode (0 straight color, 1 luminance and color
/// differences, 2 dark channel), haze color.
@compute @workgroup_size(16, 16)
fn fx_guided_plane(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let c = straight(img_a[i]);
    let mode = pu(K);
    var v = c;
    if (mode == 1u) {
        let y = luma709(c);
        v = vec3<f32>(y, c.b - y, c.r - y);
    } else if (mode == 2u) {
        let a = max(p3(K + 1u), vec3<f32>(1e-3));
        let d = clamp(min(min(c.r / a.r, c.g / a.g), c.b / a.b), 0.0, 1.0);
        v = vec3<f32>(d);
    }
    img_out[i] = vec4<f32>(v, 1.0);
}

/// The squares of a plane (`enhance::guided`).
@compute @workgroup_size(16, 16)
fn guided_sq(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i].rgb;
    img_out[i] = vec4<f32>(p * p, 1.0);
}

/// a = variance / (variance + eps), from the blurred plane (a) and its blurred squares (b).
/// K: eps (3).
@compute @workgroup_size(16, 16)
fn guided_a(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let m = img_a[i].rgb;
    let var_ = max(img_b[i].rgb - m * m, vec3<f32>(0.0));
    img_out[i] = vec4<f32>(var_ / (var_ + p3(K)), 1.0);
}

/// b = mean − a·mean, from the blurred plane (a) and a (b).
@compute @workgroup_size(16, 16)
fn guided_b(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let m = img_a[i].rgb;
    img_out[i] = vec4<f32>(m - img_b[i].rgb * m, 1.0);
}

/// The coefficients a (frame a, maybe smaller, enlarged) times the plane (frame b, full size).
@compute @workgroup_size(16, 16)
fn guided_mul(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let sx = f32(a_w()) / f32(out_w());
    let sy = f32(a_h()) / f32(out_h());
    let a = sample_a_mirror((f32(id.x) + 0.5) * sx, (f32(id.y) + 0.5) * sy).rgb;
    img_out[i] = vec4<f32>(a * img_b[i].rgb, 1.0);
}

/// That product (frame a, full size) plus the coefficients b (frame b, maybe smaller, enlarged).
@compute @workgroup_size(16, 16)
fn guided_add(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let sx = f32(b_w()) / f32(out_w());
    let sy = f32(b_h()) / f32(out_h());
    let b = sample_b_mirror((f32(id.x) + 0.5) * sx, (f32(id.y) + 0.5) * sy).rgb;
    img_out[i] = vec4<f32>(img_a[i].rgb + b, 1.0);
}

/// Noise reduction (`enhance::denoise_join`): picture (a), smoothed plane (b). K: detail kept.
@compute @workgroup_size(16, 16)
fn fx_denoise_join(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let v = img_b[i].rgb;
    let r = v.x + v.z;
    let b = v.x + v.y;
    let s = vec3<f32>(r, (v.x - 0.2126 * r - 0.0722 * b) / 0.7152, b);
    img_out[i] = premul(s + (c - s) * pf(K), p.a);
}

/// How much a color is of skin (`enhance::skin`).
fn skin(c: vec3<f32>) -> f32 {
    let hc = hue_chroma(c);
    let mx = max(max(c.r, c.g), c.b);
    var s = 0.0;
    if (mx > 1e-6) { s = hc.y / mx; }
    let hue = hue_match(hc.x, hc.y, 0.4, 0.35, 0.3);
    let saturation = 1.0 - smooth01(clamp((s - 0.6) / 0.25, 0.0, 1.0));
    let light = smooth01(clamp((mx - 0.12) / 0.15, 0.0, 1.0));
    return hue * saturation * light;
}

/// Skin smoothing (`enhance::skin_join`): picture (a), smoothed color (b). K: how much is
/// smoothed, how much lightened, skin only.
@compute @workgroup_size(16, 16)
fn fx_skin_join(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    var w = 1.0;
    if (pf(K + 2u) > 0.5) { w = skin(c); }
    let k = pf(K) * w;
    let lift = 0.25 * pf(K + 1u) * w;
    let s = c + (img_b[i].rgb - c) * k;
    img_out[i] = premul(s + (vec3<f32>(1.0) - s) * lift, p.a);
}

/// Clarity (`enhance::clarity_join`): picture (a), smoothed color (b). K: amount.
@compute @workgroup_size(16, 16)
fn fx_clarity_join(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let q = img_b[i].rgb;
    let k = pf(K);
    var out: vec3<f32>;
    if (k >= 0.0) {
        out = c + vec3<f32>(1.5 * k * (luma709(c) - luma709(q)));
    } else {
        out = c + (q - c) * -k;
    }
    img_out[i] = premul(out, p.a);
}

/// Dehaze (`enhance::dehaze_join`): picture (a), smoothed dark channel (b). K: amount, haze
/// color.
@compute @workgroup_size(16, 16)
fn fx_dehaze_join(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let k = pf(K);
    let a = p3(K + 1u);
    let d = img_b[i].r;
    var out: vec3<f32>;
    if (k >= 0.0) {
        let t = max(1.0 - 0.95 * k * d, 0.1);
        out = clamp((c - a) / t + a, vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        let fog = -k * 0.75 * (0.4 + 0.6 * d);
        out = c + (a - c) * fog;
    }
    img_out[i] = premul(out, p.a);
}

// --- Artistic (`artistic`) -------------------------------------------------------------------

/// The picture, unchanged (the plane of a glow made from the whole picture).
@compute @workgroup_size(16, 16)
fn fx_copy(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_a[i];
}

/// Weights of the eight sectors of the Kuwahara filter for an offset (in radii)
/// (`artistic::sector_weights`).
fn sector_weights(v: vec2<f32>, zeta: f32, eta: f32) -> array<f32, 8> {
    var w: array<f32, 8>;
    var x = v.x;
    var y = v.y;
    var vxx = zeta - eta * x * x;
    var vyy = zeta - eta * y * y;
    var z = max(y + vxx, 0.0);
    w[0] = z * z;
    z = max(-x + vyy, 0.0);
    w[2] = z * z;
    z = max(-y + vxx, 0.0);
    w[4] = z * z;
    z = max(x + vyy, 0.0);
    w[6] = z * z;
    let x2 = 0.70710677 * (x - y);
    let y2 = 0.70710677 * (x + y);
    x = x2;
    y = y2;
    vxx = zeta - eta * x * x;
    vyy = zeta - eta * y * y;
    z = max(y + vxx, 0.0);
    w[1] = z * z;
    z = max(-x + vyy, 0.0);
    w[3] = z * z;
    z = max(-y + vxx, 0.0);
    w[5] = z * z;
    z = max(x + vyy, 0.0);
    w[7] = z * z;
    return w;
}

/// Oil paint (`artistic::kuwahara`, then the canvas). K: radius, step, samples on each side,
/// sharpness, canvas amount, canvas period.
@compute @workgroup_size(16, 16)
fn fx_oil(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let radius = pf(K);
    let step = pf(K + 1u);
    let n = i32(pf(K + 2u));
    let q = pf(K + 3u);
    let zeta = 2.0 / radius;
    let sz = sin(0.58);
    let eta = (zeta + cos(0.58)) / (sz * sz);
    let istep = i32(step);
    var m: array<vec4<f32>, 8>;
    var wt: array<f32, 8>;
    var s2: array<vec3<f32>, 8>;
    for (var j = -n; j <= n; j++) {
        for (var k = -n; k <= n; k++) {
            let v = vec2<f32>(f32(k) * step / radius, f32(j) * step / radius);
            let d2 = v.x * v.x + v.y * v.y;
            if (d2 > 1.0) { continue; }
            let p = get_a_mirror(i32(id.x) + k * istep, i32(id.y) + j * istep);
            var w = sector_weights(v, zeta, eta);
            let sum = w[0] + w[2] + w[4] + w[6] + w[1] + w[3] + w[5] + w[7];
            if (sum <= 0.0) { continue; }
            let g = exp(-3.125 * d2) / sum;
            for (var s = 0u; s < 8u; s++) {
                let wk = w[s] * g;
                m[s] = m[s] + vec4<f32>(p.rgb * wk, p.a * wk);
                wt[s] = wt[s] + wk;
                s2[s] = s2[s] + p.rgb * p.rgb * wk;
            }
        }
    }
    var out = vec4<f32>(0.0);
    var total = 0.0;
    for (var s = 0u; s < 8u; s++) {
        let total_w = wt[s];
        if (total_w <= 1e-12) { continue; }
        let mean = m[s] / total_w;
        let var3 = abs(s2[s] / total_w - mean.rgb * mean.rgb);
        let sigma2 = var3.r + var3.g + var3.b;
        let w = 1.0 / (1.0 + fpow(8000.0 * sigma2, 0.5 * q));
        out = out + mean * w;
        total = total + w;
    }
    var p = img_a[i];
    if (total > 0.0) { p = out / total; }
    let canvas = pf(K + 4u);
    if (canvas > 0.0 && p.a > 1e-6) {
        let f = 6.2831855 / pf(K + 5u);
        let light = 1.0 + canvas * 0.12 * sin((f32(id.x) + 0.5) * f) * sin((f32(id.y) + 0.5) * f);
        p = premul(straight(p) * light, p.a);
    }
    img_out[i] = p;
}

/// Watercolor on a softly painted picture (`artistic::watercolor`). K: bleeding (pixels), edge
/// darkening, paper, wash, render scale.
@compute @workgroup_size(16, 16)
fn fx_watercolor(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let bleed = pf(K);
    let edges = pf(K + 1u);
    let paper = pf(K + 2u);
    let wash = pf(K + 3u);
    let scale = pf(K + 4u);
    let width = max(1.5 * scale, 1.0);
    let grain = paper * min(3.0 * scale, 1.0);
    let px = f32(id.x) + 0.5;
    let py = f32(id.y) + 0.5;
    let sx = px / scale;
    let sy = py / scale;
    let ox = (fbm(sx / 40.0, sy / 40.0, 0x77a1u) - 0.5) * 3.0 * bleed;
    let oy = (fbm(sx / 40.0 + 17.3, sy / 40.0 + 5.1, 0x77a2u) - 0.5) * 3.0 * bleed;
    let qx = px + ox;
    let qy = py + oy;
    let p = sample_a_mirror(qx, qy);
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let g = sobel(qx, qy, width);
    let e = min(sqrt(g.x * g.x + g.y * g.y) * 4.0, 1.0);
    let fine = fbm(sx / 3.0, sy / 3.0, 0x77a3u) - 0.5;
    let blot = fbm(sx / 90.0, sy / 90.0, 0x77a4u) - 0.5;
    let density = (1.0 - 0.6 * wash) * (1.0 + 0.9 * edges * e) * (1.0 + 0.8 * grain * fine + 0.5 * paper * blot);
    let tone = vec3<f32>(1.0, 1.0 - 0.015 * paper, 1.0 - 0.05 * paper);
    let c = straight(p);
    img_out[i] = premul(clamp(vec3<f32>(1.0) - (vec3<f32>(1.0) - c) * density, vec3<f32>(0.0), vec3<f32>(1.0)) * tone, p.a);
}

/// The darkness a halftone screen gives a color (`artistic::halftone`): 0 black ink, 1 to 4 the
/// cyan, magenta, yellow and black of the four inks, 5 colored dots.
fn halftone_darkness(c: vec3<f32>, which: u32) -> f32 {
    if (which == 0u) { return 1.0 - luma709(c); }
    if (which == 5u) { return 0.25 + 0.75 * (1.0 - luma709(c)); }
    let cyan = 1.0 - c.r;
    let magenta = 1.0 - c.g;
    let yellow = 1.0 - c.b;
    let k = min(min(cyan, magenta), yellow);
    var d = array<f32, 4>(cyan - k, magenta - k, yellow - k, k);
    return d[which - 1u];
}

/// The ink of one screen on the pixel (`artistic::halftone_ink`): its cover (w) and the color of
/// its dots (xyz).
fn halftone_ink(px: f32, py: f32, cell: f32, angle: f32, shape: u32, soft: f32, which: u32) -> vec4<f32> {
    let cx = f32(a_w()) / 2.0 + 0.3137;
    let cy = f32(a_h()) / 2.0 + 0.2741;
    let s = sin(angle);
    let c = cos(angle);
    let dx = px - cx;
    let dy = py - cy;
    let u = (dx * c + dy * s) / cell;
    let v = (dy * c - dx * s) / cell;
    let iu = floor(u);
    let iv = floor(v);
    let lines = shape == 1u;
    var cover = 0.0;
    var weight = 0.0;
    var color = vec3<f32>(0.0);
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            if (lines && i != 0) { continue; }
            var cu = iu + f32(i) + 0.5;
            if (lines) { cu = u; }
            let cv = iv + f32(j) + 0.5;
            let p = straight(sample_a_mirror(cx + (cu * c - cv * s) * cell, cy + (cu * s + cv * c) * cell));
            let k = halftone_cover(shape, halftone_darkness(p, which), vec2<f32>(u - cu, v - cv), soft);
            cover = max(cover, k);
            weight = weight + k;
            color = color + p * k;
        }
    }
    if (weight > 0.0) { color = color / weight; }
    return vec4<f32>(color, cover);
}

/// How much of the pixel the ink covers (`artistic::halftone_cover`).
fn halftone_cover(shape: u32, d0: f32, l: vec2<f32>, soft: f32) -> f32 {
    let d = clamp(d0, 0.0, 1.0);
    var r = 0.0;
    var dist = 0.0;
    if (shape == 0u) {
        if (d <= 0.7853982) { r = sqrt(d / 3.1415927); } else { r = 0.5 + (d - 0.7853982) / (1.0 - 0.7853982) * (0.70710677 - 0.5); }
        dist = sqrt(l.x * l.x + l.y * l.y);
    } else if (shape == 1u) {
        r = d * 0.5;
        dist = abs(l.y);
    } else {
        if (d <= 0.5) { r = sqrt(d * 0.5); } else { r = 1.0 - sqrt((1.0 - d) * 0.5); }
        dist = abs(l.x) + abs(l.y);
    }
    return clamp((r - dist) / (2.0 * soft) + 0.5, 0.0, 1.0) * min(r / soft, 1.0);
}

/// Halftone on a softened picture (`artistic::halftone`). K: inks, shape, cell, angle, softness,
/// ink (rgb), paper (rgb).
@compute @workgroup_size(16, 16)
fn fx_halftone(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let inks = u32(pf(K));
    let shape = u32(pf(K + 1u));
    let cell = pf(K + 2u);
    let angle = pf(K + 3u);
    let sf = pf(K + 4u);
    let ink = p3(K + 5u);
    let paper = p3(K + 8u);
    let px = f32(id.x) + 0.5;
    let py = f32(id.y) + 0.5;
    var out = paper;
    if (inks == 0u) {
        let cover = halftone_ink(px, py, cell, angle, shape, sf, 0u).w;
        out = paper + (ink - paper) * cover;
    } else if (inks == 1u) {
        var offsets = array<f32, 4>(-30.0, 30.0, -45.0, 0.0);
        for (var which = 0u; which < 4u; which++) {
            let cover = halftone_ink(px, py, cell, angle + offsets[which] * 0.017453292, shape, sf, which + 1u).w;
            if (which < 3u) {
                let only = vec3<f32>(select(0.0, 1.0, which == 0u), select(0.0, 1.0, which == 1u), select(0.0, 1.0, which == 2u));
                out = out * (vec3<f32>(1.0) - cover * only);
            } else {
                out = out * (vec3<f32>(1.0) - cover * (vec3<f32>(1.0) - ink));
            }
        }
    } else {
        let dot = halftone_ink(px, py, cell, angle, shape, sf, 5u);
        out = paper + (dot.xyz - paper) * dot.w;
    }
    img_out[i] = premul(out, img_a[i].a);
}

/// Retro screen (`artistic::retro_screen`): the picture (a) and its glow (b). K: scanlines, line
/// spacing, mask, mask strength, curvature, glow, brightness, rolling bar, flicker.
@compute @workgroup_size(16, 16)
fn fx_retro_screen(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let lines = pf(K);
    let spacing = pf(K + 1u);
    let mask = pf(K + 2u);
    let mask_amount = pf(K + 3u);
    let curvature = pf(K + 4u);
    let glow = pf(K + 5u);
    let bright = pf(K + 6u);
    let roll = pf(K + 7u);
    let flicker = pf(K + 8u);
    let fw = f32(out_w());
    let fh = f32(out_h());
    let kc = curvature * 0.12;
    let px = f32(id.x) + 0.5;
    let py = f32(id.y) + 0.5;
    let ux = px / fw * 2.0 - 1.0;
    let uy = py / fh * 2.0 - 1.0;
    let wx = ux * (1.0 + kc * uy * uy);
    let wy = uy * (1.0 + kc * ux * ux);
    let qx = (wx + 1.0) * 0.5 * fw;
    let qy = (wy + 1.0) * 0.5 * fh;
    let border = clamp(min((1.0 - abs(wx)) * fw * 0.5, (1.0 - abs(wy)) * fh * 0.5) / 1.5, 0.0, 1.0);
    let vignette = 1.0 - 0.15 * curvature * (wx * wx + wy * wy);
    let c = straight(sample_a_mirror(qx, qy));
    let g = straight(sample_b_mirror(qx, qy));
    let l = clamp(luma709(c), 0.0, 1.0);
    let t = fract(qy / spacing) - 0.5;
    let width = 0.16 + 0.2 * l;
    let profile = exp(-0.5 * (t / width) * (t / width));
    let line = 1.0 + lines * (profile * 1.6 - 1.0);
    let third = spacing / 3.0;
    let dark = 1.0 - 0.5 * mask_amount;
    let light = 1.0 + mask_amount;
    var m = vec3<f32>(1.0);
    if (mask >= 0.5 && mask_amount > 0.0) {
        let mx = px + 0.3137;
        let my = py + 0.2741;
        var shift = 0.0;
        if (u32(mask) == 2u) { shift = floor(my / spacing) % 2.0 * 1.5; }
        let idx = u32(floor(mx / third + shift) % 3.0);
        m = vec3<f32>(select(dark, light, idx == 0u), select(dark, light, idx == 1u), select(dark, light, idx == 2u));
        if (u32(mask) == 3u) {
            let col = floor(mx / spacing) % 2.0;
            if (fract((my + col * spacing) / (2.0 * spacing)) < 0.12) {
                m = m * (1.0 - 0.7 * mask_amount);
            }
        }
    }
    let bar = 1.0 - flicker * 0.12 * (0.5 + 0.5 * sin((qy / fh - roll) * 6.2831855));
    let k = line * bar * bright;
    let v = c * k * m;
    let out = (vec3<f32>(1.0) - (vec3<f32>(1.0) - v) * (vec3<f32>(1.0) - 0.7 * glow * g)) * vignette * border;
    img_out[i] = premul(out, img_a[i].a);
}

/// Threshold of the 8 × 8 Bayer matrix (`artistic::bayer8`).
fn bayer8(x: u32, y: u32) -> f32 {
    var v = 0u;
    for (var k = 0u; k < 3u; k++) {
        let xk = (x >> k) & 1u;
        let yk = (y >> k) & 1u;
        v = v | ((((xk ^ yk) << 1u) | yk) << (2u * (2u - k)));
    }
    return (f32(v) + 0.5) / 64.0;
}

/// The nearest color of the palette in T (`artistic::nearest_color`).
fn nearest_color(c: vec3<f32>, count: u32) -> vec3<f32> {
    var best = 0u;
    var d1 = 3.4e38;
    var next = 0u;
    var d2 = 3.4e38;
    for (var j = 0u; j < count; j++) {
        let e = c - vec3<f32>(T[3u * j], T[3u * j + 1u], T[3u * j + 2u]);
        let d = 0.299 * e.x * e.x + 0.587 * e.y * e.y + 0.114 * e.z * e.z;
        if (d < d1) {
            next = best;
            d2 = d1;
            best = j;
            d1 = d;
        } else if (d < d2) {
            next = j;
            d2 = d;
        }
    }
    var t = 1.0;
    if (d2 < 3.4e38) { t = 0.5 + 0.5 * smooth01(min((d2 - d1) / 1e-4, 1.0)); }
    let a = vec3<f32>(T[3u * next], T[3u * next + 1u], T[3u * next + 2u]);
    let b = vec3<f32>(T[3u * best], T[3u * best + 1u], T[3u * best + 2u]);
    return a + (b - a) * t;
}

/// Pixel art on a pixelated picture (`artistic::pixel_art`). K: block size, palette (0: the
/// picture's colors), levels, dithering, its amount, number of colors; T: the palette.
@compute @workgroup_size(16, 16)
fn fx_pixel_art(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let size = u32(pf(K));
    let bx = id.x / size;
    let by = id.y / size;
    let dither = u32(pf(K + 3u));
    var t = 0.5;
    if (dither == 1u) { t = bayer8(bx & 7u, by & 7u); } else if (dither >= 2u) { t = unit(hash3(bx, by, 0xd17eu)); }
    let off = (t - 0.5) * pf(K + 4u);
    let c = straight(p);
    var out = vec3<f32>(0.0);
    if (pf(K + 1u) < 0.5) {
        let n = pf(K + 2u) - 1.0;
        out = clamp(vec3<f32>(soft_round((c.r + off / n) * n), soft_round((c.g + off / n) * n), soft_round((c.b + off / n) * n)) / n, vec3<f32>(0.0), vec3<f32>(1.0));
    } else {
        let count = u32(pf(K + 5u));
        let spread = 1.0 / (sqrt(f32(max(count, 2u))) - 0.5);
        out = nearest_color(c + vec3<f32>(off * spread), count);
    }
    img_out[i] = premul(out, p.a);
}

/// Threshold (`artistic::threshold`). K: level, softness, dark color (rgb), light color (rgb).
@compute @workgroup_size(16, 16)
fn fx_threshold(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let t = smooth01(clamp((luma709(straight(p)) - pf(K)) / pf(K + 1u) * 0.5 + 0.5, 0.0, 1.0));
    let dark = p3(K + 2u);
    img_out[i] = premul(dark + (p3(K + 5u) - dark) * t, p.a);
}

fn solarize1(v: f32, t: f32) -> f32 {
    if (v < t) { return v / t; }
    return (1.0 - v) / (1.0 - t);
}

/// Solarize (`artistic::solarize`). K: threshold.
@compute @workgroup_size(16, 16)
fn fx_solarize(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let t = pf(K);
    img_out[i] = premul(vec3<f32>(solarize1(c.r, t), solarize1(c.g, t), solarize1(c.b, t)), p.a);
}

// --- Transform (`transform`) -----------------------------------------------------------------

/// The pixel centered at (x, y) of the picture through the projective map at P[o..o + 9], its back
/// shown or not (`transform::Homography::pixel`).
fn homography_pixel(o: u32, x: f32, y: f32, back: bool) -> vec4<f32> {
    let w = pf(o + 6u) * x + pf(o + 7u) * y + pf(o + 8u);
    if (w <= 1e-8) { return vec4<f32>(0.0); }
    let u = (pf(o) * x + pf(o + 1u) * y + pf(o + 2u)) / w;
    let v = (pf(o + 3u) * x + pf(o + 4u) * y + pf(o + 5u)) / w;
    let ux = (pf(o) - pf(o + 6u) * u) / w;
    let uy = (pf(o + 1u) - pf(o + 7u) * u) / w;
    let vx = (pf(o + 3u) - pf(o + 6u) * v) / w;
    let vy = (pf(o + 4u) - pf(o + 7u) * v) / w;
    if (!back && ux * vy - uy * vx < 0.0) { return vec4<f32>(0.0); }
    let du = min(u, 1.0 - u) / max(sqrt(ux * ux + uy * uy), 1e-12);
    let dv = min(v, 1.0 - v) / max(sqrt(vx * vx + vy * vy), 1e-12);
    let cover = clamp(0.5 + min(du, dv), 0.0, 1.0);
    if (cover <= 0.0) { return vec4<f32>(0.0); }
    return sample_a_mirror(u * f32(a_w()), v * f32(a_h())) * cover;
}

/// The picture through a projective map (`transform::Homography::pixel`). K: h0..h8, back.
@compute @workgroup_size(16, 16)
fn fx_homography(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = homography_pixel(K, f32(id.x) + 0.5, f32(id.y) + 0.5, pf(K + 9u) >= 0.5);
}

/// How far `d` is, for what grows by `g` from a pixel of the result to the next, in those pixels.
fn laid_far(d: f32, g: vec2<f32>) -> f32 { return d / max(sqrt(g.x * g.x + g.y * g.y), 1e-12); }

/// How much is seen of a pixel `inside` pixels from an edge that fades over `soft` of them (`laid::fade`).
fn laid_fade(inside: f32, soft: f32) -> f32 {
    let t = clamp((inside + 0.5) / (1.0 + soft), 0.0, 1.0);
    return t + (t * t * (3.0 - 2.0 * t) - t) * (soft / (1.0 + soft));
}

/// How much of a pixel is between two straight edges: where `n` of `w` is none, and where it is `size` of it
/// (`within` in `laid::pixel`). By how they change across and down, and what they are there.
fn laid_within(n: vec3<f32>, w: vec3<f32>, size: f32, soft: f32) -> f32 {
    let rest = size * w - n;
    return laid_fade(min(laid_far(n.z, n.xy), laid_far(rest.z, rest.xy)), soft);
}

/// How the place (x, y) of the result changes across and down, and what it is, without the bend of the lens T[o..o + 10]
/// (`laid::straight`). Past what the lens sees, it is all 0.
fn laid_straight(o: u32, x: f32, y: f32) -> mat3x3<f32> {
    let bend = T[o + 9u];
    if (bend == 0.0) { return mat3x3<f32>(1.0, 0.0, 0.0, 0.0, 1.0, 0.0, x, y, 1.0); }
    let c = T[o + 6u] * x + T[o + 7u] * y + T[o + 8u];
    let q = vec2<f32>(T[o] * x + T[o + 1u] * y + T[o + 2u], T[o + 3u] * x + T[o + 4u] * y + T[o + 5u]) / c;
    let k = 1.0 + bend * dot(q, q);
    if (c <= 1e-8 || k < 0.05) { return mat3x3<f32>(); }
    let dx = (vec2<f32>(T[o], T[o + 3u]) - T[o + 6u] * q) / c;
    let dy = (vec2<f32>(T[o + 1u], T[o + 4u]) - T[o + 7u] * q) / c;
    return mat3x3<f32>(vec3<f32>(dx, 2.0 * bend * dot(q, dx)), vec3<f32>(dy, 2.0 * bend * dot(q, dy)), vec3<f32>(q, k));
}

/// The pixel centered at (x, y) of the picture laid at the place T[o..o + 25] (`laid::pixel`). K + 2: cut at the
/// edges of the surface, its width, the radius of its corners and how wide its edges fade, for a height of 1.
fn laid_pixel(o: u32, x: f32, y: f32, most: f32) -> vec4<f32> {
    // By how they change across and down, and what they are there.
    let at = laid_straight(o + 15u, x, y);
    let nu = vec3<f32>(T[o], T[o + 1u], T[o + 2u]) * at;
    let nv = vec3<f32>(T[o + 3u], T[o + 4u], T[o + 5u]) * at;
    let nw = vec3<f32>(T[o + 6u], T[o + 7u], T[o + 8u]) * at;
    let w = nw.z;
    if (w <= 1e-8) { return vec4<f32>(0.0); }
    let u = nu.z / w;
    let v = nv.z / w;
    let gu = (nu.xy - nw.xy * u) / w;
    let gv = (nv.xy - nw.xy * v) / w;
    let sx = T[o + 9u] * u + T[o + 10u] * v + T[o + 11u];
    let sy = T[o + 12u] * u + T[o + 13u] * v + T[o + 14u];
    let gx = T[o + 9u] * gu + T[o + 10u] * gv;
    let gy = T[o + 12u] * gu + T[o + 13u] * gv;
    let sw = f32(a_w());
    let sh = f32(a_h());
    let wide = pf(K + 3u);
    let round = pf(K + 4u);
    let soft = pf(K + 5u);
    let soft_u = laid_far(soft / wide, gu);
    let soft_v = laid_far(soft, gv);
    let nx = T[o + 9u] * nu + T[o + 10u] * nv + T[o + 11u] * nw;
    let ny = T[o + 12u] * nu + T[o + 13u] * nv + T[o + 14u] * nw;
    var cover = min(laid_within(nx, nw, sw, soft_u), laid_within(ny, nw, sh, soft_v));
    if (pf(K + 2u) >= 0.5) {
        cover = min(cover, min(laid_within(nu, nw, 1.0, soft_u), laid_within(nv, nw, 1.0, soft_v)));
        let cu = abs(u - 0.5) * wide - 0.5 * wide + round;
        let cv = abs(v - 0.5) - 0.5 + round;
        if (cu > 0.0 && cv > 0.0) {
            let long = sqrt(cu * cu + cv * cv);
            let g = gu * (cu / long * wide * select(-1.0, 1.0, u >= 0.5)) + gv * (cv / long * select(-1.0, 1.0, v >= 0.5));
            cover = min(cover, laid_fade(laid_far(round - long, g), laid_far(soft, g)));
        }
    }
    if (cover <= 0.0) { return vec4<f32>(0.0); }
    let rows = max(gx.x * gx.x + gx.y * gx.y, gy.x * gy.x + gy.y * gy.y);
    let columns = max(gx.x * gx.x + gy.x * gy.x, gx.y * gx.y + gy.y * gy.y);
    let n = clamp(ceil(sqrt(max(rows, columns)) - 0.01), 1.0, most);
    var sum = vec4<f32>(0.0);
    for (var j = 0u; j < u32(n); j++) {
        let dy = (f32(j) + 0.5) / n - 0.5;
        for (var i = 0u; i < u32(n); i++) {
            let dx = (f32(i) + 0.5) / n - 0.5;
            let px = clamp(sx + dx * gx.x + dy * gx.y, 0.5, max(sw - 0.5, 0.5));
            let py = clamp(sy + dx * gy.x + dy * gy.y, 0.5, max(sh - 0.5, 0.5));
            sum = sum + sample_a(px, py);
        }
    }
    return sum * (cover / (n * n));
}

/// A picture laid flat on a surface, at each place it goes through while the shutter is open
/// (`laid::Laid::apply`). K: places, most samples across a pixel, then the edges (`laid_pixel`); table: 25 numbers
/// for each place.
@compute @workgroup_size(16, 16)
fn lay(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let count = pu(K);
    var sum = vec4<f32>(0.0);
    for (var k = 0u; k < count; k++) {
        sum = sum + laid_pixel(k * 25u, f32(id.x) + 0.5, f32(id.y) + 0.5, pf(K + 1u));
    }
    img_out[id.y * out_w() + id.x] = sum / f32(max(count, 1u));
}

/// Two pictures as wide, one beneath the other.
@compute @workgroup_size(16, 16)
fn film_stack(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let n = a_w() * a_h();
    if (i < n) { img_out[i] = img_a[i]; } else { img_out[i] = img_b[i - n]; }
}

/// Added to the distance of what is not on the surface (`film::OFF`).
const FILM_OFF: f32 = 4096.0;

/// How far inside what is seen of a surface the pixel centered at (x, y) is (`Film::far`). Table: from the result to the
/// surface (9), from the surface to its picture (9), the proportions of that picture, the distances at the points of a
/// grid. K: the radius of its corners across and down, how far from its edges it is read, pixels for a height.
fn film_far(x: f32, y: f32) -> f32 {
    let w = T[6] * x + T[7] * y + T[8];
    if (w <= 1e-8) { return FILM_OFF + 1000.0; }
    let from_ = vec2<f32>((T[0] * x + T[1] * y + T[2]) / w - 0.5, (T[3] * x + T[4] * y + T[5]) / w - 0.5);
    let round = vec2<f32>(pf(K), pf(K + 1u));
    let inside = vec2<f32>(pf(K + 2u), pf(K + 3u));
    let past = max((abs(from_) - 0.5 + round) / max(round, vec2<f32>(1e-6)), vec2<f32>(0.0));
    let on = abs(from_.x) < 0.5 && abs(from_.y) < 0.5 && !(past.x > 0.0 && past.y > 0.0 && dot(past, past) >= 1.0);
    let core = 0.5 - max(round, inside);
    let near = clamp(from_, -core, core);
    let wide = max(round - inside, vec2<f32>(0.0));
    var by = vec2<f32>(0.0);
    if (wide.x > 0.0 && wide.y > 0.0) { by = (from_ - near) / max(wide, vec2<f32>(1e-6)); }
    let long = sqrt(dot(by, by));
    if (long > 1.0) { by = by / long; }
    let p = near + by * wide + 0.5;
    let z = max(T[15] * p.x + T[16] * p.y + T[17], 1e-8);
    let at = vec2<f32>((T[9] * p.x + T[10] * p.y + T[11]) / z / T[18], (T[12] * p.x + T[13] * p.y + T[14]) / z);
    let d = clamp(-cut_figure(19u, at + 0.5) * pf(K + 4u), -1000.0, 1000.0);
    return select(d + FILM_OFF, d, on);
}

/// The picture a surface is in, and how far inside what is seen of it each pixel is (`Film::sides`).
@compute @workgroup_size(16, 16)
fn film_start(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = vec4<f32>(img_a[i].rgb, film_far(f32(id.x) + 0.5, f32(id.y) + 0.5));
}

/// The weight of a pixel for one side of the edge (`Film::weight`). K: how far from it that is, in pixels.
fn film_weight(far: f32, side: f32) -> f32 {
    if (far > 0.5 * FILM_OFF) { return 0.0; }
    let d = far * side;
    return smoothstep(0.0, pf(K), d) + select(0.0, 1e-3, d > 0.0);
}

/// One side of the edge: the surface (K + 1: 1) or what is in front (-1).
@compute @workgroup_size(16, 16)
fn film_side(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let m = film_weight(p.a, pf(K + 1u));
    img_out[i] = vec4<f32>(p.rgb * m, m);
}

/// The color of a side around a pixel, and how much of it there is: part `n` of `img_b`, `h` rows each.
fn film_color(n: u32, h: u32, at: vec2<f32>) -> vec4<f32> {
    let c = cut_part(n * h, h, at.x, at.y);
    return vec4<f32>(c.rgb / max(c.a, 1e-9), c.a);
}

/// How far from the colors around them the pixels of both sides are.
@compute @workgroup_size(16, 16)
fn film_spread(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let h = b_h() / 2u;
    let at = vec2<f32>((f32(id.x) + 0.5) * (f32(b_w()) / f32(out_w())), (f32(id.y) + 0.5) * (f32(h) / f32(out_h())));
    var out = vec4<f32>(0.0);
    let s = film_weight(p.a, 1.0);
    let f = film_weight(p.a, -1.0);
    if (s > 0.0) { let d = p.rgb - film_color(0u, h, at).rgb; out.x = dot(d, d) * s; out.y = s; }
    if (f > 0.0) { let d = p.rgb - film_color(1u, h, at).rgb; out.z = dot(d, d) * f; out.w = f; }
    img_out[i] = out;
}

/// How much of a plain surface of a strong color the pixel `c` is by its color alone (`film::keyed`).
fn film_keyed(c0: vec3<f32>, s0: vec3<f32>, f0: vec3<f32>, spread: f32) -> f32 {
    let c = c0 - luma709(c0);
    let s = s0 - luma709(s0);
    let f = f0 - luma709(f0);
    let strong = dot(s, s);
    let along = dot(c, s) / max(strong, 1e-6);
    let front = dot(f, s) / max(strong, 1e-6);
    let rest = c - s * along;
    let across = sqrt(dot(rest, rest) / max(strong, 1e-6));
    let sure = smoothstep(0.15, 0.25, sqrt(strong)) * (1.0 - smoothstep(0.002, 0.008, spread)) * (1.0 - smoothstep(0.2, 0.4, across)) * (1.0 - smoothstep(0.3, 0.6, front));
    return sure * clamp(((along - front) / max(1.0 - front, 0.1) - 0.15) / 0.7, 0.0, 1.0);
}

/// The color of the surface around each pixel, and how much of it the pixel is. K: as `film_weight`, its color on the
/// whole, and how far from it it goes.
@compute @workgroup_size(16, 16)
fn film_matte(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let h = b_h() / 3u;
    let at = vec2<f32>((f32(id.x) + 0.5) * (f32(b_w()) / f32(out_w())), (f32(id.y) + 0.5) * (f32(h) / f32(out_h())));
    let off = p.a > 0.5 * FILM_OFF;
    let far = select(p.a, p.a - FILM_OFF, off);
    let s = film_color(0u, h, at);
    let f = film_color(1u, h, at);
    let there = s.a > 1e-7;
    var share = clamp(0.5 + far / 1.5, 0.0, 1.0);
    var color = select(vec3<f32>(pf(K + 1u), pf(K + 2u), pf(K + 3u)), s.rgb, there);
    var spread = pf(K + 4u);
    if (there && f.a > 1e-7 && !off) {
        let v = cut_part(2u * h, h, at.x, at.y);
        let noise = (v.x / max(v.y, 1e-9) + v.z / max(v.w, 1e-9)) / 3.0;
        let d = s.rgb - f.rgb;
        let d2 = dot(d, d);
        let sure = smoothstep(1.0, 2.5, sqrt(d2 / max(noise, 2e-5))) * smoothstep(0.02, 0.06, sqrt(d2));
        let reach = pf(K);
        var by = clamp((dot(p.rgb - f.rgb, d) / max(d2, 1e-9) - 0.06) / 0.88, 0.0, 1.0);
        by = clamp(by + smoothstep(0.5 * reach, reach, far) - smoothstep(0.5 * reach, reach, -far), 0.0, 1.0);
        share = share + (by - share) * sure;
        spread = v.x / max(v.y, 1e-9);
    }
    var key = 0.0;
    if (f.a > 1e-7 && !off) { key = film_keyed(p.rgb, color, f.rgb, spread); }
    if (!there && key <= 0.0) { color = p.rgb; }
    img_out[i] = vec4<f32>(color, max(share, key));
}

/// How far inside a surface the pixel centered at (x, y) is, in pixels, and the way to its closest edge, inwards
/// (`Film::beside`).
fn film_beside(x: f32, y: f32) -> vec3<f32> {
    let w = T[6] * x + T[7] * y + T[8];
    if (w <= 1e-8) { return vec3<f32>(-1e6, 0.0, 0.0); }
    let wide = pf(K + 11u);
    let round = pf(K + 12u);
    let u = (T[0] * x + T[1] * y + T[2]) / w;
    let v = (T[3] * x + T[4] * y + T[5]) / w;
    let gu = vec2<f32>(T[0] - T[6] * u, T[1] - T[7] * u) / w * select(1.0, -1.0, u >= 0.5);
    let gv = vec2<f32>(T[3] - T[6] * v, T[4] - T[7] * v) / w * select(1.0, -1.0, v >= 0.5);
    let cu = abs(u - 0.5) * wide - 0.5 * wide + round;
    let cv = abs(v - 0.5) - 0.5 + round;
    if (cu > 0.0 && cv > 0.0 && round > 0.0) {
        let long = sqrt(cu * cu + cv * cv);
        let g = gu * (cu / long * wide) + gv * (cv / long);
        let l = max(sqrt(dot(g, g)), 1e-12);
        return vec3<f32>((round - long) / l, g / l);
    }
    let lu = max(sqrt(dot(gu, gu)), 1e-12);
    let lv = max(sqrt(dot(gv, gv)), 1e-12);
    let across = min(u, 1.0 - u) / lu;
    let down = min(v, 1.0 - v) / lv;
    if (across < down) { return vec3<f32>(across, gu / lu); }
    return vec3<f32>(down, gv / lv);
}

/// The picture a surface is in, `by` pixels further from (x, y) along `n`, and a little along the edge there.
fn film_read(x: f32, y: f32, n: vec2<f32>, by: f32, unit: f32) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    for (var i = 0u; i < 3u; i++) {
        let k = (f32(i) * 2.0 - 2.0) * unit;
        sum = sum + cut_part(0u, out_h(), x + n.x * by - n.y * k, y + n.y * by + n.x * k).rgb;
    }
    return sum / 3.0;
}

/// The pixel `p` centered at (x, y), past the edges of what is laid, without what the surface left there of its color, and
/// how much that one is to be seen in its place (`Film::hemmed`).
fn film_hem(x: f32, y: f32, p: vec3<f32>) -> vec4<f32> {
    let unit = pf(K + 10u);
    let b = film_beside(x, y);
    let n = b.yz;
    let far = abs(b.x) / unit;
    if (far >= 3.0) { return vec4<f32>(0.0); }
    let by = 2.0 * unit - b.x;
    let covered = sample_a_mirror(x + n.x * by, y + n.y * by).a;
    let s = film_read(x, y, n, 4.0 * unit - b.x, unit);
    let o = film_read(x, y, n, -4.0 * unit - b.x, unit);
    let d = s - o;
    let c = p - o;
    let light = vec3<f32>(0.2126, 0.7152, 0.0722);
    let dl = dot(d, light);
    let cl = dot(c, light);
    let dc = d - dl;
    let left = vec3<f32>(dl * clamp(cl * dl / max(dl * dl, 1e-7), 0.0, 1.0)) + dc * clamp(dot(c - cl, dc) / max(dot(dc, dc), 1e-7), 0.0, 1.0);
    let long = sqrt(max(dot(d, d), 1e-9));
    let rest = c - left;
    let sure = smoothstep(0.04, 0.12, long) * (1.0 - smoothstep(0.15, 0.4, sqrt(dot(rest, rest)) / long)) * (1.0 - smoothstep(1.8, 3.0, far));
    return vec4<f32>(p - left, sure * covered);
}

/// A picture laid on a surface (`img_a`), in the picture that surface is in (`img_b`; beneath it, `film_matte` if K is
/// 1) (`Film::dressed`). K + 1: its light, what shines on it, its colors where it is lit, and where it is not; 1: what it
/// left where something is in front goes away; a pixel of its picture if what it left past its edges does, its
/// proportions, the radius of its corners. Table: from the result to the surface (9).
@compute @workgroup_size(16, 16)
fn film_dress(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let l = img_a[i];
    let p = img_b[i].rgb;
    var side = vec4<f32>(p, 1.0);
    if (pf(K) > 0.5) { side = img_b[out_w() * out_h() + i]; }
    let m = side.a;
    let left = l.a * m * clamp(4.0 * (1.0 - m), 0.0, 1.0) * pf(K + 9u);
    let seen = side.rgb + (p - side.rgb) * clamp((m - 0.9) * 10.0, 0.0, 1.0);
    let bright = max(vec3<f32>(pf(K + 3u), pf(K + 4u), pf(K + 5u)), vec3<f32>(0.06));
    let dark = vec3<f32>(pf(K + 6u), pf(K + 7u), pf(K + 8u));
    let c = l.rgb * (1.0 + (clamp(seen / bright, vec3<f32>(0.0), vec3<f32>(3.0)) - 1.0) * pf(K + 1u));
    let shine = clamp(seen - dark, vec3<f32>(0.0), vec3<f32>(1.0)) * pf(K + 2u);
    var out = vec4<f32>((c + shine * max(l.a - c, vec3<f32>(0.0))) * m + left * (p - side.rgb), l.a * m);
    if (pf(K + 10u) > 0.0 && out.a < 1.0) {
        let hem = film_hem(f32(id.x) + 0.5, f32(id.y) + 0.5, p);
        out = out + vec4<f32>(hem.rgb, 1.0) * (hem.a * m * (1.0 - out.a));
    }
    img_out[i] = out;
}

/// Signed distance to a rectangle of half sizes `hw` × `hh` with corners of radius `r`
/// (`transform::rounded_box`).
fn rounded_box(dx: f32, dy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = abs(dx) - hw + r;
    let qy = abs(dy) - hh + r;
    return sqrt(max(qx, 0.0) * max(qx, 0.0) + max(qy, 0.0) * max(qy, 0.0)) + min(max(qx, qy), 0.0) - r;
}

/// Video wall (`transform::Wall::paint`): the picture `img_a` on every screen, or on one only
/// (the others from `img_b` if there is one below, the gap color otherwise). K: columns, rows,
/// gap, cell width and height, screen width and height, scale, radius, mirror, bias, gap color
/// (premultiplied, 4), screen (-1: all), below.
@compute @workgroup_size(16, 16)
fn fx_wall(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let n = pf(K);
    let m = pf(K + 1u);
    let g = pf(K + 2u);
    let cw = pf(K + 3u);
    let ch = pf(K + 4u);
    let k = pf(K + 7u);
    let mirror = pu(K + 9u);
    let gap = p4(K + 11u);
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let ci = clamp(floor((x - 0.3137 - g / 2.0) / (cw + g)), 0.0, n - 1.0);
    let cj = clamp(floor((y - 0.2741 - g / 2.0) / (ch + g)), 0.0, m - 1.0);
    let only = pf(K + 15u);
    if (only >= 0.0 && abs(cj * n + ci - only) > 0.5) {
        if (pf(K + 16u) > 0.5) { img_out[i] = img_b[i]; } else { img_out[i] = gap; }
        return;
    }
    var dx = x - (g + ci * (cw + g) + cw / 2.0);
    var dy = y - (g + cj * (ch + g) + ch / 2.0);
    let d = rounded_box(dx, dy, pf(K + 5u) / 2.0, pf(K + 6u) / 2.0, pf(K + 8u)) - pf(K + 10u);
    let cover = clamp(0.5 - d, 0.0, 1.0);
    if ((mirror & 1u) != 0u && ci - 2.0 * floor(ci * 0.5) > 0.5) { dx = -dx; }
    if ((mirror & 2u) != 0u && cj - 2.0 * floor(cj * 0.5) > 0.5) { dy = -dy; }
    var c = vec4<f32>(0.0);
    if (cover > 0.0) { c = sample_a_mirror(f32(a_w()) / 2.0 + dx / k, f32(a_h()) / 2.0 + dy / k); }
    img_out[i] = lerp4(gap, c, cover);
}

/// Where along one axis a pixel of tiles takes its color from (`transform::tile_coord`).
fn tile_coord(p: f32, size: f32, frame: f32, offset: f32, off: f32, mirror: bool) -> f32 {
    let u = (p - frame / 2.0) / size + 0.5 - offset;
    let t = floor(u - off / size);
    var f = u - t;
    if (mirror && t - 2.0 * floor(t * 0.5) > 0.5) { f = 1.0 - f; }
    return f * frame;
}

/// Tiles (`transform::tile`). K: tile width and height, offsets (in tiles), mirror.
@compute @workgroup_size(16, 16)
fn fx_tile(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let mirror = pf(K + 4u) > 0.5;
    let sx = tile_coord(f32(id.x) + 0.5, pf(K), f32(a_w()), pf(K + 2u), 0.3137, mirror);
    let sy = tile_coord(f32(id.y) + 0.5, pf(K + 1u), f32(a_h()), pf(K + 3u), 0.2741, mirror);
    img_out[i] = sample_a_mirror(sx, sy);
}

/// One point of a little planet (`transform::planet_at`). K: mode, center x and y, radius,
/// turn, seamless.
fn planet_at(x: f32, y: f32) -> vec4<f32> {
    let dx = x - pf(K + 1u);
    let dy = y - pf(K + 2u);
    let r = sqrt(dx * dx + dy * dy);
    var a = atan2(dx, -dy) / 6.2831855 + 0.5 + pf(K + 4u);
    a = a - floor(a);
    if (pf(K + 5u) > 0.5) { a = 1.0 - abs(2.0 * a - 1.0); }
    var v = r / pf(K + 3u);
    if (pf(K) < 0.5) { v = 1.0 - v; }
    let h = f32(a_h());
    return sample_a_mirror(a * f32(a_w()), clamp(clamp(v, 0.0, 1.0) * h, 0.5, h - 0.5));
}

/// Little planet or tunnel (`transform::little_planet`): four points per pixel.
@compute @workgroup_size(16, 16)
fn fx_little_planet(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    var acc = planet_at(x - 0.125, y - 0.375) * 0.25;
    acc = acc + planet_at(x + 0.375, y - 0.125) * 0.25;
    acc = acc + planet_at(x + 0.125, y + 0.375) * 0.25;
    acc = acc + planet_at(x - 0.375, y + 0.125) * 0.25;
    img_out[i] = acc;
}

/// Signed distance to a loupe's edge (`transform::loupe_edge`).
fn loupe_edge(shape: f32, dx: f32, dy: f32, r: f32) -> f32 {
    if (shape < 0.5) { return sqrt(dx * dx + dy * dy) - r; }
    return rounded_box(dx, dy, r, r, 0.25 * r);
}

/// A loupe over the picture (`transform::magnifier`). K: center x and y, radius, magnification,
/// shape, border width, border color (premultiplied, 4), shadow.
@compute @workgroup_size(16, 16)
fn fx_magnifier(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let cx = pf(K);
    let cy = pf(K + 1u);
    let r = pf(K + 2u);
    let zoom = pf(K + 3u);
    let shape = pf(K + 4u);
    let border = pf(K + 5u);
    let dx = f32(id.x) + 0.5 - cx;
    let dy = f32(id.y) + 0.5 - cy;
    let d = loupe_edge(shape, dx, dy, r);
    let ds = loupe_edge(shape, dx, dy - 0.08 * r, r) - border;
    let sa = pf(K + 10u) * 0.55 * (1.0 - smooth01(clamp(ds / (0.35 * r + 1.0), 0.0, 1.0)));
    let p = img_a[i];
    var base = vec4<f32>(p.rgb * (1.0 - sa), p.a * (1.0 - sa) + sa);
    base = lerp4(base, p4(K + 6u), clamp(0.5 - (d - border), 0.0, 1.0) * min(border, 1.0));
    let inside = clamp(0.5 - d, 0.0, 1.0);
    if (inside <= 0.0) { img_out[i] = base; return; }
    img_out[i] = lerp4(base, sample_a_mirror(cx + dx / zoom, cy + dy / zoom), inside);
}

/// Flip (`transform::Flip`). K: horizontally, vertically.
@compute @workgroup_size(16, 16)
fn fx_flip(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    var sx = i32(id.x);
    var sy = i32(id.y);
    if (pf(K) > 0.5) { sx = i32(a_w()) - 1 - sx; }
    if (pf(K + 1u) > 0.5) { sy = i32(a_h()) - 1 - sy; }
    img_out[i] = get_a(sx, sy);
}

// --- Generate (`generate`) ----------------------------------------------------------------------
//
// K: how the picture is drawn (its choice, the blend mode's code), then each effect's values.

/// The generated pixel `g` drawn with the picture's pixel `d` (`generate::drawn`).
fn gen_draw(d: vec4<f32>, g: vec4<f32>) -> vec4<f32> {
    switch pu(K) {
        case 0u: { return g; }
        case 1u: { return over(g, d); }
        case 2u: { return over(d, g); }
        case 3u: { return g * d.a; }
        default: { return over(layer_pixel(pu(K + 1u), d, g), d); }
    }
}

fn gen_lerp(a: f32, b: f32, t: f32) -> f32 { return a + (b - a) * t; }

/// Stop `i` of the stops at `at` (`generate::stop`).
fn stop_at(at: u32, i: u32) -> vec4<f32> {
    let j = at + 4u * i;
    return vec4<f32>(pf(j), pf(j + 1u), pf(j + 2u), pf(j + 3u));
}

/// `n0` stops at `at`, evenly spaced, at `t` (`generate::stops_at`).
fn stops_at(at: u32, n0: u32, t: f32) -> vec4<f32> {
    let n = max(n0, 2u);
    let seg = clamp(t, 0.0, 1.0) * f32(n - 1u);
    let i = min(u32(floor(seg)), n - 2u);
    return lerp4(stop_at(at, i), stop_at(at, i + 1u), seg - f32(i));
}

/// A mix of stops (OKLab times alpha, alpha) back to a premultiplied pixel (`generate::lab_color`).
fn lab_color(m: vec4<f32>, dither: f32) -> vec4<f32> {
    if (m.a <= 1e-6) { return vec4<f32>(0.0); }
    let lab = vec3<f32>(m.x / m.a, m.y / m.a, m.z / m.a);
    let l0 = 1.0 * lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z;
    let m0 = 1.0 * lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z;
    let s0 = 1.0 * lab.x - 0.0894841775 * lab.y - 1.291485548 * lab.z;
    let l3 = l0 * l0 * l0;
    let m3 = m0 * m0 * m0;
    let s3 = s0 * s0 * s0;
    let r = 4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3;
    let g = -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3;
    let b = -0.0041960863 * l3 - 0.7034186147 * m3 + 1.707614701 * s3;
    return premul(vec3<f32>(display_encode(r) + dither, display_encode(g) + dither, display_encode(b) + dither), m.a);
}

/// A triangular dither of about a level in 8 bits (`generate::dither_at`).
fn dither_at(x: u32, y: u32) -> f32 {
    let h = hash_u32(x ^ hash_u32(y ^ 0x2c1b3c6du));
    return (unit(h) - unit(hash_u32(h))) / 255.0;
}

/// A gradient (`generate::gradient_at`). K + 2: shape, repeat, number of stops, start and end
/// (pixels), then four stops.
fn gradient_at(x: f32, y: f32) -> vec4<f32> {
    let shape = pu(K + 2u);
    let n = pu(K + 4u);
    let at = K + 9u;
    if (shape == 4u) {
        let u = clamp(x / f32(out_w()), 0.0, 1.0);
        let v = clamp(y / f32(out_h()), 0.0, 1.0);
        return lerp4(lerp4(stop_at(at, 0u), stop_at(at, 1u), u), lerp4(stop_at(at, 3u), stop_at(at, 2u), u), v);
    }
    let dx = pf(K + 7u) - pf(K + 5u);
    let dy = pf(K + 8u) - pf(K + 6u);
    let len = max(sqrt(dx * dx + dy * dy), 1e-3);
    let px = x - pf(K + 5u);
    let py = y - pf(K + 6u);
    var t: f32;
    var slope: f32;
    switch shape {
        case 0u: {
            t = (px * dx + py * dy) / (len * len);
            slope = 1.0 / len;
        }
        case 1u: {
            t = sqrt(px * px + py * py) / len;
            slope = 1.0 / len;
        }
        case 2u: {
            let a = atan2(dx * py - dy * px, dx * px + dy * py) / 6.2831855;
            t = a - floor(a);
            slope = 1.0 / max(6.2831855 * sqrt(px * px + py * py), 1e-3);
        }
        default: {
            let ux = dx / len;
            let uy = dy / len;
            t = (abs(px * ux + py * uy) + abs(py * ux - px * uy)) / len;
            slope = 1.4142135 / len;
        }
    }
    var u = t;
    var wraps = shape == 2u;
    if (shape != 2u) {
        switch pu(K + 3u) {
            case 1u: {
                u = t - floor(t);
                wraps = true;
            }
            case 2u: {
                let m = t - 2.0 * floor(t * 0.5);
                u = select(m, 2.0 - m, m > 1.0);
            }
            default: { u = clamp(t, 0.0, 1.0); }
        }
    }
    let c = stops_at(at, n, u);
    let e = min(u, 1.0 - u) / slope;
    if (wraps && e < 0.5) {
        return lerp4(c, stops_at(at, n, select(0.0, 1.0, u < 0.5)), 0.5 - e);
    }
    return c;
}

/// Gradient (`generate::Gradient`).
@compute @workgroup_size(16, 16)
fn fx_gradient(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let g = lab_color(gradient_at(f32(id.x) + 0.5, f32(id.y) + 0.5), dither_at(id.x, id.y));
    img_out[i] = gen_draw(img_a[i], g);
}

fn fade(t: f32) -> f32 { return t * t * t * (t * (t * 6.0 - 15.0) + 10.0); }

/// One of Perlin's gradient directions dotted with (x, y, z) (`generate::grad`).
fn grad3(h0: u32, x: f32, y: f32, z: f32) -> f32 {
    let h = h0 & 15u;
    let u = select(y, x, h < 8u);
    var v = z;
    if (h < 4u) {
        v = y;
    } else if (h == 12u || h == 14u) {
        v = x;
    }
    return select(-u, u, (h & 1u) == 0u) + select(-v, v, (h & 2u) == 0u);
}

/// Gradient noise in three dimensions (`generate::gnoise`).
fn gnoise(x: f32, y: f32, z: f32, salt: u32) -> f32 {
    let xi = floor(x);
    let yi = floor(y);
    let zi = floor(z);
    let fx = x - xi;
    let fy = y - yi;
    let fz = z - zi;
    let ix = bitcast<u32>(i32(xi));
    let iy = bitcast<u32>(i32(yi));
    let iz = bitcast<u32>(i32(zi));
    let hz0 = hash_u32(iz ^ salt);
    let hz1 = hash_u32((iz + 1u) ^ salt);
    let c000 = grad3(hash_u32(ix ^ hash_u32(iy ^ hz0)), fx, fy, fz);
    let c100 = grad3(hash_u32((ix + 1u) ^ hash_u32(iy ^ hz0)), fx - 1.0, fy, fz);
    let c010 = grad3(hash_u32(ix ^ hash_u32((iy + 1u) ^ hz0)), fx, fy - 1.0, fz);
    let c110 = grad3(hash_u32((ix + 1u) ^ hash_u32((iy + 1u) ^ hz0)), fx - 1.0, fy - 1.0, fz);
    let c001 = grad3(hash_u32(ix ^ hash_u32(iy ^ hz1)), fx, fy, fz - 1.0);
    let c101 = grad3(hash_u32((ix + 1u) ^ hash_u32(iy ^ hz1)), fx - 1.0, fy, fz - 1.0);
    let c011 = grad3(hash_u32(ix ^ hash_u32((iy + 1u) ^ hz1)), fx, fy - 1.0, fz - 1.0);
    let c111 = grad3(hash_u32((ix + 1u) ^ hash_u32((iy + 1u) ^ hz1)), fx - 1.0, fy - 1.0, fz - 1.0);
    let u = fade(fx);
    let v = fade(fy);
    let w = fade(fz);
    let near = gen_lerp(gen_lerp(c000, c100, u), gen_lerp(c010, c110, u), v);
    let far = gen_lerp(gen_lerp(c001, c101, u), gen_lerp(c011, c111, u), v);
    return gen_lerp(near, far, w);
}

/// Octaves of noise, by kind, about 0 to 1 (`generate::fractal`).
fn fractal(x: f32, y: f32, z: f32, octaves: u32, detail: f32, kind: u32, salt: u32) -> f32 {
    var px = x;
    var py = y;
    var pz = z;
    var sum = 0.0;
    var amp = 1.0;
    var norm = 0.0;
    for (var o = 0u; o < octaves; o = o + 1u) {
        let n = gnoise(px, py, pz, salt + o);
        var v = n;
        if (kind == 1u) {
            v = abs(n);
        } else if (kind == 2u) {
            v = (1.0 - abs(n)) * (1.0 - abs(n));
        }
        sum = sum + amp * v;
        norm = norm + amp;
        amp = amp * detail;
        let qx = 1.6 * px - 1.2 * py + 17.3;
        let qy = 1.2 * px + 1.6 * py + 9.1;
        px = qx;
        py = qy;
        pz = 2.0 * pz + 3.7;
    }
    let v = sum / norm;
    switch kind {
        case 0u: { return 0.5 + 0.9 * v; }
        case 1u: { return 1.8 * v; }
        case 2u: { return v; }
        default: { return 0.5 + 0.5 * sin(3.1415927 * (0.5 * x + 4.0 * v)); }
    }
}

/// Fractal noise (`generate::noise_at`). K + 2: kind, octaves, detail, contrast, brightness, cell,
/// drift x and y, evolution, seed, then two stops.
@compute @workgroup_size(16, 16)
fn fx_fractal_noise(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let nx = (x - 0.5 * f32(out_w())) / pf(K + 7u) + pf(K + 8u);
    let ny = (y - 0.5 * f32(out_h())) / pf(K + 7u) + pf(K + 9u);
    let v0 = fractal(nx, ny, pf(K + 10u), pu(K + 3u), pf(K + 4u), pu(K + 2u), 1000u * pu(K + 11u));
    let v = clamp((v0 - 0.5) * pf(K + 5u) + 0.5 + pf(K + 6u), 0.0, 1.0);
    img_out[i] = gen_draw(img_a[i], lab_color(stops_at(K + 12u, 2u, v), 0.0));
}

/// Turbulent displace (`generate::turbulent_at`). K: amount and cell (pixels), octaves, drift x
/// and y, evolution, seed.
@compute @workgroup_size(16, 16)
fn fx_turbulent(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let nx = (x - 0.5 * f32(out_w())) / pf(K + 1u) + pf(K + 3u);
    let ny = (y - 0.5 * f32(out_h())) / pf(K + 1u) + pf(K + 4u);
    let salt = 1000u * pu(K + 6u) + 77u;
    let octaves = pu(K + 2u);
    let dx = fractal(nx, ny, pf(K + 5u), octaves, 0.5, 0u, salt) - 0.5;
    let dy = fractal(nx + 31.7, ny + 47.3, pf(K + 5u), octaves, 0.5, 0u, salt + 40u) - 0.5;
    img_out[i] = sample_a_mirror(x + 1.6 * pf(K) * dx, y + 1.6 * pf(K) * dy);
}

/// How much of a line `th` pixels thick covers a pixel `d` from its middle (`generate::line_cover`).
fn line_cover(d: f32, th: f32) -> f32 { return clamp(min(0.5 * th + 0.5 - d, th), 0.0, 1.0); }

/// Distance from `u` to the nearest multiple of `size` (`generate::to_line`).
fn to_line(u: f32, size: f32) -> f32 {
    let f = u / size + 0.5;
    return (f - floor(f) - 0.5) * size;
}

/// A square wave of period two cells (`generate::checker_wave`).
fn checker_wave(u: f32, size: f32) -> f32 {
    let f = u / size;
    let i = floor(f);
    let sign = 1.0 - 2.0 * (i - 2.0 * floor(i * 0.5));
    let e = min(f - i, 1.0 - (f - i)) * size;
    return sign * clamp(2.0 * e, 0.0, 1.0);
}

/// Grid (`generate::grid_at`). K + 2: pattern, cell and thickness (pixels), cosine and sine of
/// its turn, anchor, offsets (pixels), then its color and background (premultiplied).
@compute @workgroup_size(16, 16)
fn fx_grid(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let size = pf(K + 3u);
    let th = pf(K + 4u);
    let c = pf(K + 5u);
    let s = pf(K + 6u);
    let dx = f32(id.x) + 0.5 - pf(K + 7u);
    let dy = f32(id.y) + 0.5 - pf(K + 8u);
    let u = c * dx + s * dy + pf(K + 9u);
    let v = c * dy - s * dx + pf(K + 10u);
    var cover: f32;
    switch pu(K + 2u) {
        case 0u: { cover = max(line_cover(abs(to_line(u, size)), th), line_cover(abs(to_line(v, size)), th)); }
        case 1u: {
            let du = to_line(u, size);
            let dv = to_line(v, size);
            cover = line_cover(sqrt(du * du + dv * dv), th);
        }
        case 2u: { cover = 0.5 + 0.5 * checker_wave(u, size) * checker_wave(v, size); }
        default: {
            let minor = max(line_cover(abs(to_line(u, size)), th), line_cover(abs(to_line(v, size)), th));
            let major = max(line_cover(abs(to_line(u, 5.0 * size)), 2.0 * th), line_cover(abs(to_line(v, 5.0 * size)), 2.0 * th));
            cover = max(0.45 * minor, major);
        }
    }
    let color = vec4<f32>(pf(K + 11u), pf(K + 12u), pf(K + 13u), pf(K + 14u));
    let back = vec4<f32>(pf(K + 15u), pf(K + 16u), pf(K + 17u), pf(K + 18u));
    img_out[i] = gen_draw(img_a[i], lerp4(back, color, cover));
}

/// The random number of cell (i, j) (`generate::cell_point`).
fn cell_hash(i: i32, j: i32) -> u32 {
    return hash_u32(bitcast<u32>(i) ^ hash_u32(bitcast<u32>(j) ^ hash_u32(pu(K + 8u) ^ 0x6d2b79f5u)));
}

/// The point of a cell within it (`generate::cell_point`).
fn cell_point(h: u32) -> vec2<f32> {
    let r = pf(K + 4u);
    let phase = 6.2831855 * (unit(hash_u32(h ^ 0x1b87u)) + pf(K + 5u));
    let px = 0.5 + r * (unit(h) - 0.5) + 0.25 * r * cos(phase);
    let py = 0.5 + r * (unit(hash_u32(h)) - 0.5) + 0.25 * r * sin(phase);
    return vec2<f32>(clamp(px, 0.02, 0.98), clamp(py, 0.02, 0.98));
}

/// Cells (`generate::cells_at`). K + 2: style, cell (pixels), randomness, phase, thickness,
/// contrast, seed, the lattice's origin, two stops, then brightness.
@compute @workgroup_size(16, 16)
fn fx_cells(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let size = pf(K + 3u);
    let gx = (f32(id.x) + 0.5 - pf(K + 9u)) / size;
    let gy = (f32(id.y) + 0.5 - pf(K + 10u)) / size;
    let cx = i32(floor(gx));
    let cy = i32(floor(gy));
    var d1 = 9.0;
    var d2 = 9.0;
    var id1 = 0u;
    var id2 = 0u;
    for (var jj = -1; jj <= 1; jj = jj + 1) {
        for (var ii = -1; ii <= 1; ii = ii + 1) {
            let ci = cx + ii;
            let cj = cy + jj;
            let h = cell_hash(ci, cj);
            let p = cell_point(h);
            let ddx = f32(ci) + p.x - gx;
            let ddy = f32(cj) + p.y - gy;
            let d = sqrt(ddx * ddx + ddy * ddy);
            if (d < d1) {
                d2 = d1;
                id2 = id1;
                d1 = d;
                id1 = h;
            } else if (d < d2) {
                d2 = d;
                id2 = h;
            }
        }
    }
    let edge = 0.5 * (d2 - d1) * size;
    var v: f32;
    switch pu(K + 2u) {
        case 0u: {
            let r = min(d1 / 0.7, 1.0);
            v = 1.0 - r * r;
        }
        case 1u: { v = clamp(2.0 * (d2 - d1), 0.0, 1.0); }
        case 2u: { v = line_cover(edge, pf(K + 6u)); }
        default: {
            let v1 = unit(hash_u32(id1 ^ 0x51edu));
            let v2 = unit(hash_u32(id2 ^ 0x51edu));
            v = v1 + (v2 - v1) * 0.5 * clamp(1.0 - 2.0 * edge, 0.0, 1.0);
        }
    }
    let c = clamp((v - 0.5) * pf(K + 7u) + 0.5 + pf(K + 19u), 0.0, 1.0);
    img_out[i] = gen_draw(img_a[i], lab_color(stops_at(K + 11u, 2u, c), 0.0));
}

/// Sunburst (`generate::sunburst_at`). K + 2: rays, their width, turn, twist (turns per pixel),
/// softness, glow, center (pixels), the frame's height, then two stops (between, on the rays).
@compute @workgroup_size(16, 16)
fn fx_sunburst(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let dx = f32(id.x) + 0.5 - pf(K + 8u);
    let dy = f32(id.y) + 0.5 - pf(K + 9u);
    let r = sqrt(dx * dx + dy * dy);
    let rays = pf(K + 2u);
    let width = pf(K + 3u);
    let a = atan2(dy, dx) / 6.2831855 + pf(K + 4u) + pf(K + 5u) * r;
    let f = a * rays;
    let s = f - floor(f);
    var e: f32;
    if (s < width) {
        e = min(s, width - s);
    } else {
        e = -min(s - width, 1.0 - s);
    }
    let period = 6.2831855 * r / rays;
    let soft = 1.0 + pf(K + 6u) * 0.5 * min(width, 1.0 - width) * period;
    let cover = clamp(0.5 + e * period / soft, 0.0, 1.0);
    let c = lab_color(stops_at(K + 12u, 2u, cover), 0.0);
    let g = pf(K + 7u) * (1.0 - smooth01(min(r / (0.75 * pf(K + 10u)), 1.0)));
    let sc = straight(c);
    img_out[i] = gen_draw(img_a[i], premul(sc + (vec3<f32>(1.0) - sc) * g, c.a));
}

/// Fill (`generate::Fill`). K + 2: its color (premultiplied).
@compute @workgroup_size(16, 16)
fn fx_fill(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = gen_draw(img_a[i], vec4<f32>(pf(K + 2u), pf(K + 3u), pf(K + 4u), pf(K + 5u)));
}

// --- Titles (`title`) ----------------------------------------------------------------------

/// Field cell (i, j) of a title (coverage, distance, opacity, highlight): outside, nothing, far
/// and no letter (`title::texel`). Params from K: draw, code, field x0, y0, w, h, reach, outline
/// width…
fn title_texel(i: i32, j: i32) -> vec4<f32> {
    let fw = i32(pf(K + 4u));
    let fh = i32(pf(K + 5u));
    if (i < 0 || j < 0 || i >= fw || j >= fh) { return vec4<f32>(0.0, pf(K + 6u), 0.0, 0.0); }
    let o = 4u * u32(j * fw + i);
    return vec4<f32>(T[o], T[o + 1u], T[o + 2u], T[o + 3u]);
}

fn title_mix(a: vec4<f32>, b: vec4<f32>, t: f32) -> vec4<f32> {
    return a * (1.0 - t) + b * t;
}

/// The field between its cells, at (x, y) of the frame (`title::bilinear`).
fn title_bilinear(x: f32, y: f32) -> vec4<f32> {
    let gx = x - pf(K + 2u) - 0.5;
    let gy = y - pf(K + 3u) - 0.5;
    let fx = floor(gx);
    let fy = floor(gy);
    let tx = gx - fx;
    let ty = gy - fy;
    let i = i32(fx);
    let j = i32(fy);
    let top = title_mix(title_texel(i, j), title_texel(i + 1, j), tx);
    let bottom = title_mix(title_texel(i, j + 1), title_texel(i + 1, j + 1), tx);
    return title_mix(top, bottom, ty);
}

/// Signed distance to the background's rounded rectangle (`title::box_sdf`).
fn title_box(x: f32, y: f32) -> f32 {
    let qx = x - pf(K + 34u);
    let qy = y - pf(K + 35u);
    let c = pf(K + 36u);
    let s = pf(K + 37u);
    let lx = qx * c + qy * s;
    let ly = -qx * s + qy * c;
    let r = pf(K + 40u);
    let ax = abs(lx) - (pf(K + 38u) - r);
    let ay = abs(ly) - (pf(K + 39u) - r);
    let mx = max(ax, 0.0);
    let my = max(ay, 0.0);
    return sqrt(mx * mx + my * my) + min(max(ax, ay), 0.0) - r;
}

/// Premultiplied color of the straight one at K + o, times a (`title::layer`).
fn title_layer(o: u32, a0: f32) -> vec4<f32> {
    let a = pf(K + o + 3u) * a0;
    return vec4<f32>(pf(K + o) * a, pf(K + o + 1u) * a, pf(K + o + 2u) * a, a);
}

/// The letters' color, toward the highlight's as much as they are lit (`title::fill_layer`).
fn title_fill(lit: f32, a0: f32) -> vec4<f32> {
    let c = vec4<f32>(pf(K + 8u), pf(K + 9u), pf(K + 10u), pf(K + 11u)) * (1.0 - lit)
        + vec4<f32>(pf(K + 41u), pf(K + 42u), pf(K + 43u), pf(K + 44u)) * lit;
    let a = c.w * a0;
    return vec4<f32>(c.x * a, c.y * a, c.z * a, a);
}

fn title_smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

/// A title: its shadow, background, glow, outline and letters, each over the one before
/// (`title::title_pixel`), drawn with the picture (`gen_draw`).
@compute @workgroup_size(16, 16)
fn fx_title(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let px = f32(id.x) + 0.5;
    let py = f32(id.y) + 0.5;
    let t = title_texel(i32(id.x) - i32(pf(K + 2u)), i32(id.y) - i32(pf(K + 3u)));
    let cov = t.x;
    let d = t.y;
    let shown = t.z;
    let lit = t.w;
    let w = pf(K + 7u);
    let fill = title_fill(lit, cov * shown);
    var ring = 0.0;
    if (w > 0.0) { ring = clamp(w + 0.5 - d, 0.0, 1.0) * min(w, 1.0); }
    let fill_alpha = pf(K + 11u) * (1.0 - lit) + pf(K + 44u) * lit;
    let outline = title_layer(12u, ring * (1.0 - cov * (1.0 - fill_alpha)) * shown);
    var glow = vec4<f32>(0.0);
    if (pf(K + 16u) > 0.0) {
        let g = max(d - w, 0.0) / pf(K + 17u);
        glow = title_layer(18u, pf(K + 16u) * exp(-g * g) * shown);
    }
    let boxed = pf(K + 38u) > 0.0 && pf(K + 33u) > 0.0;
    var shadow = vec4<f32>(0.0);
    if (pf(K + 22u) > 0.0) {
        let sx = px - pf(K + 23u);
        let sy = py - pf(K + 24u);
        let soft = max(pf(K + 25u), 0.5);
        let s = title_bilinear(sx, sy);
        var a = (1.0 - title_smooth(-soft, soft, s.y - w)) * s.z;
        if (boxed) { a = max(a, (1.0 - title_smooth(-soft, soft, title_box(sx, sy))) * pf(K + 33u)); }
        shadow = title_layer(26u, pf(K + 22u) * a);
    }
    var background = vec4<f32>(0.0);
    if (boxed) { background = title_layer(30u, clamp(0.5 - title_box(px, py), 0.0, 1.0)); }
    img_out[i] = gen_draw(img_a[i], over(fill, over(outline, over(glow, over(background, shadow)))));
}

// --- Repair (`repair`) ----------------------------------------------------------------------

/// Deflicker: average luminance of region (rx, ry) of the frame in slot `s` of the cells stacked
/// in `img_a` (64 × 36 each), or of the whole of it (`repair::region_mean`: the same sums, in the
/// same order).
fn deflicker_mean(s: u32, rx: u32, ry: u32, regions: bool) -> f32 {
    var sum = 0.0;
    if (regions) {
        for (var cy = 0u; cy < 4u; cy = cy + 1u) {
            for (var cx = 0u; cx < 4u; cx = cx + 1u) {
                sum = sum + luma709(img_a[(s * 36u + ry * 4u + cy) * 64u + rx * 4u + cx].rgb);
            }
        }
        return sum / 16.0;
    }
    for (var y = 0u; y < 36u; y = y + 1u) {
        for (var x = 0u; x < 64u; x = x + 1u) {
            sum = sum + luma709(img_a[(s * 36u + y) * 64u + x].rgb);
        }
    }
    return sum / 2304.0;
}

/// Deflicker: the gain of each region (`repair::deflicker_gains`), in r: its median over the pu(K)
/// frames whose cells are stacked in `img_a` (now first) divided by its own, at most ×2 or ½, to
/// the power K+1; K+2: by regions (1) or for the whole picture.
@compute @workgroup_size(16, 16)
fn deflicker_gains(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let n = min(pu(K), 25u);
    let regions = pf(K + 2u) > 0.5;
    var v: array<f32, 25>;
    for (var s = 0u; s < n; s = s + 1u) {
        v[s] = deflicker_mean(s, id.x, id.y, regions);
    }
    let center = v[0];
    for (var i = 1u; i < n; i = i + 1u) {
        let x = v[i];
        var j = i;
        while (j > 0u && v[j - 1u] > x) {
            v[j] = v[j - 1u];
            j = j - 1u;
        }
        v[j] = x;
    }
    var median = v[n / 2u];
    if (n % 2u == 0u) {
        median = (v[n / 2u - 1u] + v[n / 2u]) * 0.5;
    }
    var gain = 1.0;
    if (center >= 1e-3) {
        gain = clamp(median / center, 0.5, 2.0);
    }
    img_out[id.y * out_w() + id.x] = vec4<f32>(pow(gain, pf(K + 1u)), 0.0, 0.0, 0.0);
}

/// Deflicker: `img_a` times the gains of `img_b`, bilinear between the centers of its regions
/// (`repair::deflicker_apply`).
@compute @workgroup_size(16, 16)
fn deflicker_apply(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let gw = b_w();
    let gh = b_h();
    let gx = clamp((f32(id.x) + 0.5) * f32(gw) / f32(out_w()) - 0.5, 0.0, f32(gw - 1u));
    let gy = clamp((f32(id.y) + 0.5) * f32(gh) / f32(out_h()) - 0.5, 0.0, f32(gh - 1u));
    let x0 = u32(floor(gx));
    let y0 = u32(floor(gy));
    let x1 = min(x0 + 1u, gw - 1u);
    let y1 = min(y0 + 1u, gh - 1u);
    let tx = gx - f32(x0);
    let ty = gy - f32(y0);
    let top = img_b[y0 * gw + x0].r * (1.0 - tx) + img_b[y0 * gw + x1].r * tx;
    let bottom = img_b[y1 * gw + x0].r * (1.0 - tx) + img_b[y1 * gw + x1].r * tx;
    let g = top * (1.0 - ty) + bottom * ty;
    let p = img_a[i];
    img_out[i] = vec4<f32>(p.r * g, p.g * g, p.b * g, p.a);
}

/// Dust: a pixel of frame `slot` (0: now, `img_a`; 1: the frame before and 2: the frame after,
/// stacked in `img_b`), the edges extended.
fn dust_px(slot: u32, x: i32, y: i32) -> vec4<f32> {
    let w = a_w();
    let h = a_h();
    let cx = u32(clamp(x, 0, i32(w) - 1));
    let cy = u32(clamp(y, 0, i32(h) - 1));
    if (slot == 0u) { return img_a[cy * w + cx]; }
    return img_b[((slot - 1u) * h + cy) * w + cx];
}

/// Dust: how much of a pixel is in this frame only (`repair::dust_spot`).
fn dust_spot(x: i32, y: i32, t: f32) -> f32 {
    let c = luma709(dust_px(0u, x, y).rgb);
    let b = luma709(dust_px(1u, x, y).rgb);
    let a = luma709(dust_px(2u, x, y).rgb);
    let db = c - b;
    let da = c - a;
    if (db * da <= 0.0) { return 0.0; }
    let apart = min(abs(db), abs(da));
    let agree = abs(b - a);
    return smoothstep(t, t * 1.5, apart) * (1.0 - smoothstep(t * 0.5, t, agree));
}

/// Dust and dead pixels (`repair::dust_pixel`): K the threshold, K+1 the hot and dead pixels
/// too, K+2 shown in red.
@compute @workgroup_size(16, 16)
fn dust(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let t = pf(K);
    let x = i32(id.x);
    let y = i32(id.y);
    var k = 0.0;
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            k = max(k, dust_spot(x + dx, y + dy, t));
        }
    }
    let c = dust_px(0u, x, y);
    var out = lerp4(c, (dust_px(1u, x, y) + dust_px(2u, x, y)) * 0.5, k);
    var removed = k;
    if (pf(K + 1u) > 0.5) {
        let l = luma709(c.rgb);
        var lo = 3.4e38;
        var hi = -3.4e38;
        var sum = vec4<f32>(0.0);
        var offsets = array<vec2<i32>, 8>(vec2<i32>(-1, -1), vec2<i32>(0, -1), vec2<i32>(1, -1), vec2<i32>(-1, 0), vec2<i32>(1, 0), vec2<i32>(-1, 1), vec2<i32>(0, 1), vec2<i32>(1, 1));
        for (var j = 0; j < 8; j = j + 1) {
            let n = dust_px(0u, x + offsets[j].x, y + offsets[j].y);
            let ln = luma709(n.rgb);
            lo = min(lo, ln);
            hi = max(hi, ln);
            sum = sum + n;
        }
        let odd = max(l - hi, lo - l);
        let kp = smoothstep(t, t * 1.5, odd);
        out = lerp4(out, sum * 0.125, kp);
        removed = max(removed, kp);
    }
    if (pf(K + 2u) > 0.5) {
        out = lerp4(out, vec4<f32>(c.a, 0.0, 0.0, c.a), removed);
    }
    img_out[id.y * out_w() + id.x] = out;
}

/// Temporal noise reduction: bilinear sample of the frame around (`img_b`), its edges extended
/// (`repair::sample_clamped`).
fn tnr_sample(x: f32, y: f32) -> vec4<f32> {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let tx = fx - x0;
    let ty = fy - y0;
    let ix = i32(x0);
    let iy = i32(y0);
    let top = lerp4(get_b_clamped(ix, iy), get_b_clamped(ix + 1, iy), tx);
    let bottom = lerp4(get_b_clamped(ix, iy + 1), get_b_clamped(ix + 1, iy + 1), tx);
    return lerp4(top, bottom, ty);
}

/// Temporal noise reduction: where pixel (x, y) of now is in the frame around, in pixels, and
/// how much the motion leaves unexplained there (`repair::motion`; the flow in T).
fn tnr_motion(x: u32, y: u32, fw: u32, fh: u32) -> vec3<f32> {
    let sx = f32(a_w()) / f32(fw);
    let sy = f32(a_h()) / f32(fh);
    let px = f32(x) + 0.5;
    let py = f32(y) + 0.5;
    var g = flow_at(px / sx - 0.5, py / sy - 0.5, fw, fh);
    for (var n = 0; n < 2; n = n + 1) {
        let mx = px + g.x * sx * 0.5;
        let my = py + g.y * sy * 0.5;
        g = flow_at(mx / sx - 0.5, my / sy - 0.5, fw, fh);
    }
    let mx = px + g.x * sx * 0.5;
    let my = py + g.y * sy * 0.5;
    return vec3<f32>(g.x * sx, g.y * sy, miss_at(mx / sx - 0.5, my / sy - 0.5, fw, fh));
}

/// Temporal noise reduction: one frame around (`img_b`) added to the sums in `img_out` (twice
/// the frame's height: the weighted colors, then the weights in r) where it agrees with now
/// (`img_a`; `repair::denoise_tap`). K: sigma; K+1: along the flow in T (K+2, K+3 its size).
@compute @workgroup_size(16, 16)
fn tnr_acc(@builtin(global_invocation_id) id: vec3<u32>) {
    let w = a_w();
    let h = a_h();
    if (id.x >= w || id.y >= h) { return; }
    var f = vec3<f32>(0.0);
    if (pf(K + 1u) > 0.5) {
        f = tnr_motion(id.x, id.y, pu(K + 2u), pu(K + 3u));
    }
    let sx = f32(id.x) + 0.5 + f.x;
    let sy = f32(id.y) + 0.5 + f.y;
    var box_now = vec4<f32>(0.0);
    var box_other = vec4<f32>(0.0);
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            box_now = box_now + get_a_clamped(i32(id.x) + dx, i32(id.y) + dy);
            box_other = box_other + tnr_sample(sx + f32(dx), sy + f32(dy));
        }
    }
    let d = (box_now + box_other * -1.0) * (1.0 / 9.0);
    let apart = max(max(max(abs(d.r), abs(d.g)), abs(d.b)), abs(d.a)) / max(pf(K), 1e-4);
    let k = exp(-apart * apart) * (1.0 - clamp(f.z, 0.0, 1.0));
    let i = id.y * w + id.x;
    img_out[i] = img_out[i] + tnr_sample(sx, sy) * k;
    img_out[w * h + i] = img_out[w * h + i] + vec4<f32>(k, 0.0, 0.0, 0.0);
}

/// Temporal noise reduction: now (`img_a`) and the sums of the frames around (`img_b`, see
/// `tnr_acc`), averaged.
@compute @workgroup_size(16, 16)
fn tnr_end(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let n = out_w() * out_h();
    img_out[i] = (img_a[i] + img_b[i]) * (1.0 / (1.0 + img_b[n + i].r));
}

/// Patch: whether a point (pixels) is inside the pu(K + 4) windows of the mask in T
/// (`repair::patch`, `MaskOp::weight`).
fn patch_inside(x: f32, y: f32) -> bool {
    let h = f32(a_h());
    let pixel = 1.0 / h;
    let u = (x - f32(a_w()) * 0.5) * pixel;
    let v = (y - h * 0.5) * pixel;
    return mask_weight(pu(K + 4u), u, v, pixel) > 1e-3;
}

fn patch_reach(p: f32, d: f32, n: f32) -> f32 {
    if (d > 1e-6) { return (n - 0.5 - p) / d; }
    if (d < -1e-6) { return (0.5 - p) / d; }
    return 3.4e38;
}

/// Patch: how far the mask ends in a direction (`repair::patch_ray`).
fn patch_ray(px: f32, py: f32, dx: f32, dy: f32) -> f32 {
    let edge = max(min(patch_reach(px, dx, f32(a_w())), patch_reach(py, dy, f32(a_h()))), 0.0);
    var lo = 0.0;
    var hi = 1.0;
    loop {
        if (hi >= edge) {
            hi = edge;
            if (patch_inside(px + edge * dx, py + edge * dy)) { return edge; }
            break;
        }
        if (!patch_inside(px + hi * dx, py + hi * dy)) { break; }
        lo = hi;
        hi = hi * 2.0;
    }
    for (var n = 0; n < 6; n = n + 1) {
        let mid = (lo + hi) * 0.5;
        if (patch_inside(px + mid * dx, py + mid * dy)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    return min(hi + 2.0, edge);
}

/// Patch: the picture around a point, softened (`repair::patch_soft`).
fn patch_soft(x: f32, y: f32) -> vec4<f32> {
    return (sample_a_mirror(x - 0.75, y - 0.75) + sample_a_mirror(x + 0.75, y - 0.75) + sample_a_mirror(x - 0.75, y + 0.75) + sample_a_mirror(x + 0.75, y + 0.75)) * 0.25;
}

/// Patch (`repair::patch`): inside the mask in T, the picture K+1, K+2 pixels away plus the
/// difference around the mask interpolated from 24 directions, times K+3; or (K = 1) the
/// surroundings alone.
@compute @workgroup_size(16, 16)
fn fx_patch(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let fill = pf(K) > 0.5;
    let off = vec2<f32>(pf(K + 1u), pf(K + 2u));
    let px = f32(id.x) + 0.5;
    let py = f32(id.y) + 0.5;
    if (!patch_inside(px, py)) {
        img_out[i] = img_a[i];
        return;
    }
    var sum = vec4<f32>(0.0);
    var total = 0.0;
    for (var j = 0u; j < 24u; j = j + 1u) {
        let a = (f32(j) + 0.5) * 6.2831855 / 24.0;
        let dx = cos(a);
        let dy = sin(a);
        let r = patch_ray(px, py, dx, dy);
        let qx = px + r * dx;
        let qy = py + r * dy;
        let around = patch_soft(qx, qy);
        var d = around;
        if (!fill) {
            d = around + patch_soft(qx + off.x, qy + off.y) * -1.0;
        }
        let k = 1.0 / max(r, 0.5);
        sum = sum + d * k;
        total = total + k;
    }
    let dd = sum * (1.0 / total);
    if (fill) {
        img_out[i] = dd;
    } else {
        img_out[i] = sample_a_mirror(px + off.x, py + off.y) + dd * pf(K + 3u);
    }
}

// --- Animate (`animate`) ---------------------------------------------------------------------

/// An animation over its shutter (`animate::Plan::pixel`): the average of the picture through each
/// pose, by its opacity, revealed by a wipe. K: samples, wipe (a, b, c: cover = a·x + b·y + c),
/// then for each sample its map (9) and opacity.
@compute @workgroup_size(16, 16)
fn fx_animate(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let n = pu(K);
    var acc = vec4<f32>(0.0);
    for (var s = 0u; s < n; s++) {
        let o = K + 4u + 10u * s;
        acc = acc + homography_pixel(o, x, y, true) * pf(o + 9u);
    }
    let cover = clamp(pf(K + 1u) * x + pf(K + 2u) * y + pf(K + 3u), 0.0, 1.0);
    img_out[i] = acc * (1.0 / f32(n) * cover);
}

// --- Particles and light (`particles`) --------------------------------------------------------

/// A disc of radius `r` at distance `d`, its edge `soft` pixels wide (`particles::soft_disc`).
fn soft_disc(d: f32, r: f32, soft: f32) -> f32 {
    return 1.0 - smooth01(clamp((d - r) / soft + 0.5, 0.0, 1.0));
}

/// How much of the pixel centered at (x, y) the particle at T[o..o + 13] covers
/// (`particles::cover`).
fn particle_cover(o: u32, x: f32, y: f32) -> f32 {
    let dx = x - T[o];
    let dy = y - T[o + 1u];
    let a1 = T[o + 2u];
    let a2 = T[o + 3u];
    let a3 = T[o + 4u];
    let a4 = T[o + 5u];
    let shape = u32(T[o + 10u] + 0.5);
    let soft = T[o + 11u];
    let d = sqrt(dx * dx + dy * dy);
    if (shape == 0u) {
        return soft_disc(d, a1, soft);
    } else if (shape == 1u) {
        return soft_disc(d, a1, soft) * (0.55 + 0.45 * smooth01(clamp((d / a1 - 0.6) / 0.4, 0.0, 1.0)));
    } else if (shape == 2u) {
        let vv = max(a1 * a1 + a2 * a2, 1e-6);
        let s = clamp((dx * a1 + dy * a2) / vv, 0.0, 1.0);
        let ex = dx - a1 * s;
        let ey = dy - a2 * s;
        return soft_disc(sqrt(ex * ex + ey * ey), a3, soft) * (0.35 + 0.65 * (1.0 - s));
    } else if (shape == 3u) {
        let g = clamp(1.0 - d / a2, 0.0, 1.0);
        return max(soft_disc(d, a1, soft), g * g * 0.6);
    } else if (shape == 4u) {
        let lx = dx * a3 + dy * a4;
        let ly = -dx * a4 + dy * a3;
        let g = clamp(1.0 - d / (a2 * 0.35), 0.0, 1.0);
        var k = max(soft_disc(d, a1, soft), g * g * 0.5);
        let r1 = clamp(1.0 - abs(lx) / a2, 0.0, 1.0);
        let r2 = clamp(1.0 - abs(ly) / a2, 0.0, 1.0);
        k = max(k, r1 * r1 * soft_disc(abs(ly), a1 * 0.3, soft));
        return max(k, r2 * r2 * soft_disc(abs(lx), a1 * 0.3, soft));
    }
    let lx = dx * a3 + dy * a4;
    let ly = -dx * a4 + dy * a3;
    let q = max(abs(lx) - a1, abs(ly) - a2);
    return 1.0 - smooth01(clamp(q / soft + 0.5, 0.0, 1.0));
}

/// Particles (`particles::draw`): K their number, K+1 one to screen them (light), zero to lay
/// them over; T, 13 values each (`particles::Dot`), far ones first.
@compute @workgroup_size(16, 16)
fn fx_particles(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    var l = vec4<f32>(0.0);
    let n = pu(K);
    for (var j = 0u; j < n; j++) {
        let o = 13u * j;
        let reach = T[o + 12u];
        if (abs(x - T[o]) > reach || abs(y - T[o + 1u]) > reach) { continue; }
        let k = particle_cover(o, x, y) * T[o + 9u];
        if (k <= 0.0) { continue; }
        l = vec4<f32>(T[o + 6u] * k, T[o + 7u] * k, T[o + 8u] * k, k) + l * (1.0 - k);
    }
    let s = img_a[i];
    if (pu(K + 1u) == 1u) {
        img_out[i] = s + l - s * l;
    } else {
        img_out[i] = l + s * (1.0 - l.a);
    }
}

/// The light of the leak in K..K+33 at (x, y) (`particles::leak_light`).
fn leak_light(x: f32, y: f32) -> vec3<f32> {
    var l = vec3<f32>(0.0);
    for (var k = 0u; k < 4u; k++) {
        let o = K + 6u * k;
        let dx = x - pf(o);
        let dy = y - pf(o + 1u);
        let r = pf(o + 2u);
        l += vec3<f32>(pf(o + 3u), pf(o + 4u), pf(o + 5u)) * exp(-(dx * dx + dy * dy) / (r * r));
    }
    let w = f32(out_w());
    let h = f32(out_h());
    let side = u32(pf(K + 24u));
    var dist = min(min(x, w - x), min(y, h - y));
    if (side == 0u) { dist = x; } else if (side == 1u) { dist = w - x; } else if (side == 2u) { dist = y; } else if (side == 3u) { dist = h - y; }
    l += vec3<f32>(pf(K + 26u), pf(K + 27u), pf(K + 28u)) * exp(-dist / pf(K + 25u));
    if (pf(K + 29u) > 0.5) {
        let n = value_noise(x * pf(K + 32u) + pf(K + 30u), y * pf(K + 32u) + 3.0, u32(pf(K + 31u)));
        l = l * (0.3 + 1.4 * n * n);
    }
    return clamp(l, vec3<f32>(0.0), vec3<f32>(1.0));
}

/// Light leak (`particles::leak_over`): its light screened onto `img_a`.
@compute @workgroup_size(16, 16)
fn fx_light_leak(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let l = leak_light(f32(id.x) + 0.5, f32(id.y) + 0.5);
    let lv = vec4<f32>(l, max(max(l.r, l.g), l.b));
    let s = img_a[i];
    img_out[i] = s + lv - s * lv;
}

/// The picture beneath (`img_b`), copied: the plane of the frosted glass.
@compute @workgroup_size(16, 16)
fn fx_below(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_b[i];
}

/// `keying::glass`: the clip `img_a` turned to glass over `img_b` (the picture beneath,
/// blurred): tint K, haze K+1.
@compute @workgroup_size(16, 16)
fn fx_glass(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let s = img_a[i];
    let b = img_b[i];
    let tint = pf(K);
    let g = b.rgb * ((1.0 - tint) * s.a) + s.rgb * tint;
    img_out[i] = vec4<f32>(g + (vec3<f32>(s.a) - g) * pf(K + 1u), s.a);
}

/// Mix of an effect (`fx::apply_mixed`): `img_a` (the picture it received) blended with
/// `img_b` (its result) by K.
@compute @workgroup_size(16, 16)
fn fx_mix(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_a[i] + (img_b[i] - img_a[i]) * pf(K);
}

/// Masked effect (`fx::apply_masked`): `img_a` (the picture received) toward `img_b` (the
/// effect's result) by K (the mix) times the mask of the pu(K + 1) windows packed in `T`.
@compute @workgroup_size(16, 16)
fn fx_mask_mix(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let h = f32(out_h());
    let pixel = 1.0 / h;
    let u = (f32(id.x) + 0.5 - f32(out_w()) * 0.5) * pixel;
    let v = (f32(id.y) + 0.5 - h * 0.5) * pixel;
    let m = mask_weight(pu(K + 1u), u, v, pixel);
    img_out[i] = img_a[i] + (img_b[i] - img_a[i]) * (min(pf(K), 1.0) * m);
}

/// Mask effect, start (`cutout`): the picture, then beneath it (rows out_h / 2 and on) its matte,
/// from the pu(K) windows packed in `T`.
@compute @workgroup_size(16, 16)
fn cut_start(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let h = a_h();
    if (id.y < h) { img_out[i] = img_a[i]; return; }
    let pixel = 1.0 / f32(h);
    let u = (f32(id.x) + 0.5 - f32(out_w()) * 0.5) * pixel;
    let v = (f32(id.y - h) + 0.5 - f32(h) * 0.5) * pixel;
    img_out[i] = vec4<f32>(mask_weight(pu(K), u, v, pixel));
}

/// The picture times its matte, both in `img_a` (`cut_start`).
@compute @workgroup_size(16, 16)
fn cut_inside(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_a[i] * img_a[out_w() * out_h() + i].a;
}

/// The line between the two sides of the edge (`cutout::line`), from the averages of what is
/// inside (`img_a`) and of the whole picture (`img_b`): (a, b), then beneath, how sure it is.
/// K: contrast, prior.
@compute @workgroup_size(16, 16)
fn cut_line(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let n = a_w() * a_h();
    let beneath = id.y >= a_h();
    let j = select(i, i - n, beneath);
    let inside = img_a[j];
    let all = img_b[j];
    let outside = all.a - inside.a;
    if (inside.a < 1e-4 || outside < 1e-4) { img_out[i] = vec4<f32>(0.0); return; }
    let f = inside.rgb / inside.a;
    let b = (all.rgb - inside.rgb) / outside;
    let d = f - b;
    let d2 = dot(d, d);
    let sure = smoothstep(0.03, 0.15, min(inside.a, outside) / all.a) * smoothstep(0.04, 0.12, sqrt(d2));
    if (beneath) { img_out[i] = vec4<f32>(sure); return; }
    let k = pf(K) * sure / max(d2, 1e-6);
    let at = (0.5 - 0.5 * pf(K) + pf(K + 1u) * (inside.a / all.a - 0.5)) * sure - dot(b, d) * k;
    img_out[i] = vec4<f32>(d * k, at);
}

/// `img_b` between its pixels, mirrored outside, in its half that starts at row `start` (the
/// halves of `cut_line`; `Frame::sample_mirror`).
fn cut_sample(start: u32, x: f32, y: f32) -> vec4<f32> { return cut_part(start, b_h() / 2u, x, y); }

/// The same in its `h` rows from `start`.
fn cut_part(start: u32, h: u32, x: f32, y: f32) -> vec4<f32> {
    let w = b_w();
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = floor(fx);
    let y0 = floor(fy);
    let tx = fx - x0;
    let ty = fy - y0;
    let xa = mirror_index(i32(x0), w);
    let xb = mirror_index(i32(x0) + 1, w);
    let ya = (start + mirror_index(i32(y0), h)) * w;
    let yb = (start + mirror_index(i32(y0) + 1, h)) * w;
    return lerp4(lerp4(img_b[ya + xa], img_b[ya + xb], tx), lerp4(img_b[yb + xa], img_b[yb + xb], tx), ty);
}

/// One pass of the smart edge (`cutout::settle`): each pixel goes to the side its color is
/// closest to. `img_a`: the picture and its matte beneath; `img_b`: `cut_line`.
@compute @workgroup_size(16, 16)
fn cut_side(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let h = out_h() / 2u;
    if (id.y < h) { img_out[i] = img_a[i]; return; }
    let m = img_a[i].a;
    let half = b_h() / 2u;
    let x = (f32(id.x) + 0.5) * (f32(b_w()) / f32(out_w()));
    let y = (f32(id.y - h) + 0.5) * (f32(half) / f32(h));
    let s = cut_sample(half, x, y).a;
    var share = 0.0;
    if (s > 1e-3) {
        let l = cut_sample(0u, x, y);
        share = clamp((dot(l.rgb, straight(img_a[i - h * out_w()])) + l.a) / s, 0.0, 1.0);
    }
    img_out[i] = vec4<f32>(m + (share - m) * s);
}

/// The cut-out from the picture and its matte beneath (`img_a`). K: share kept outside, 1 to show
/// the matte.
@compute @workgroup_size(16, 16)
fn cut_show(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let c = img_a[i];
    let m = img_a[out_w() * out_h() + i].a;
    if (pf(K + 1u) > 0.5) {
        img_out[i] = vec4<f32>(vec3<f32>(m * c.a), 1.0);
    } else {
        img_out[i] = c * (m + (1.0 - m) * pf(K));
    }
}

/// Stabilization (`stabilize::warp`): each pixel reads `img_a` at the inverse motion of its
/// position, in frame heights from the center: K, K+1 = (a, b) of its linear part
/// (p' = (a·u − b·v, b·u + a·v)), K+2, K+3 = its offset. Transparent outside.
@compute @workgroup_size(16, 16)
fn stabilize(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let w = f32(a_w());
    let h = f32(a_h());
    let u = (f32(id.x) + 0.5 - w * 0.5) / h;
    let v = (f32(id.y) + 0.5 - h * 0.5) / h;
    let a = pf(K);
    let b = pf(K + 1u);
    let su = a * u - b * v + pf(K + 2u);
    let sv = b * u + a * v + pf(K + 3u);
    img_out[id.y * out_w() + id.x] = sample_a(su * h + w * 0.5, sv * h + h * 0.5);
}

// ---------------------------------------------------------------------------------------------
// Distortions and stylize effects (`distort`, `stylize`)

/// Uniform random number in [0, 1) (`stylize::unit`).
fn unit(h: u32) -> f32 { return f32(h >> 8u) / 16777216.0; }

/// Hash of three numbers (`stylize::hash3`).
fn hash3(a: u32, b: u32, c: u32) -> u32 { return hash_u32(a ^ hash_u32(b ^ hash_u32(c))); }

/// A staircase with slightly softened steps (`stylize::soft_round`).
fn soft_round(x: f32) -> f32 {
    let i = floor(x);
    return i + smooth01(clamp((x - i - 0.46) / 0.08, 0.0, 1.0));
}

/// Where each pixel takes its color from (`distort::Warp`). K: mode (0 lens, 1 twirl, 2 bulge,
/// 3 waves, 4 ripples, 5 mirror, 6 kaleidoscope), mirror outside (1) or transparent (0), center
/// x, y, then the mode's values (`Warp::params`).
@compute @workgroup_size(16, 16)
fn fx_warp(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let cx = pf(K + 2u);
    let cy = pf(K + 3u);
    let dx = x - cx;
    let dy = y - cy;
    var s = vec2<f32>(x, y);
    switch pu(K) {
        case 0u: {
            let ir = pf(K + 6u);
            let r2 = (dx * dx + dy * dy) * (ir * ir);
            let f = pf(K + 5u) * (1.0 + pf(K + 4u) * r2);
            s = vec2<f32>(cx + dx * f, cy + dy * f);
        }
        case 1u: {
            let r = sqrt(dx * dx + dy * dy);
            let radius = pf(K + 5u);
            if (r < radius) {
                let t = 1.0 - r / radius;
                let phi = pf(K + 4u) * t * t;
                let sn = sin(phi);
                let cs = cos(phi);
                s = vec2<f32>(cx + dx * cs + dy * sn, cy - dx * sn + dy * cs);
            }
        }
        case 2u: {
            let radius = pf(K + 5u);
            let u = (dx * dx + dy * dy) / (radius * radius);
            if (u < 1.0) {
                let f = 1.0 - pf(K + 4u) * (1.0 - u) * (1.0 - u);
                s = vec2<f32>(cx + dx * f, cy + dy * f);
            }
        }
        case 3u: {
            let cs = pf(K + 7u);
            let sn = pf(K + 8u);
            let along = dx * cs + dy * sn;
            let push = pf(K + 4u) * sin(pf(K + 5u) * along - pf(K + 6u));
            s = vec2<f32>(x - sn * push, y + cs * push);
        }
        case 4u: {
            let k = pf(K + 5u);
            let r2 = dx * dx + dy * dy;
            let r = sqrt(r2);
            let push = pf(K + 4u) * sin(k * r - pf(K + 6u)) * r / (r2 + 1.0 / (k * k));
            s = vec2<f32>(x + dx * push, y + dy * push);
        }
        case 5u: {
            let nx = pf(K + 4u);
            let ny = pf(K + 5u);
            let side = dx * nx + dy * ny;
            if (side > 0.0) {
                s = vec2<f32>(x - 2.0 * side * nx, y - 2.0 * side * ny);
            }
        }
        default: {
            let r = sqrt(dx * dx + dy * dy);
            let rot = pf(K + 5u);
            let wedge = 6.2831855 / pf(K + 4u);
            let theta = atan2(dy, dx) - rot;
            var a = theta - wedge * floor(theta / wedge);
            if (a > wedge / 2.0) { a = wedge - a; }
            s = vec2<f32>(cx + r * cos(a + rot), cy + r * sin(a + rot));
        }
    }
    var c: vec4<f32>;
    if (pu(K + 1u) == 1u) { c = sample_a_mirror(s.x, s.y); } else { c = sample_a(s.x, s.y); }
    img_out[id.y * out_w() + id.x] = c;
}

fn grain_value(i: f32, j: f32, salt: u32) -> f32 {
    let h = hash3(u32(i), u32(j), salt);
    return (unit(h) + unit(hash_u32(h)) + unit(hash_u32(h ^ 0x9e3779b9u)) - 1.5) * 2.0;
}

/// Smooth grain noise of channel `ch` (`stylize::grain_noise`).
fn grain_noise(x: f32, y: f32, inv_cell: f32, frame: u32, ch: u32) -> f32 {
    let gx = x * inv_cell;
    let gy = y * inv_cell;
    let ix = floor(gx);
    let iy = floor(gy);
    let tx = smooth01(gx - ix);
    let ty = smooth01(gy - iy);
    let salt = frame * 4u + ch;
    let v00 = grain_value(ix, iy, salt);
    let v10 = grain_value(ix + 1.0, iy, salt);
    let v01 = grain_value(ix, iy + 1.0, salt);
    let v11 = grain_value(ix + 1.0, iy + 1.0, salt);
    let top = v00 + (v10 - v00) * tx;
    let bottom = v01 + (v11 - v01) * tx;
    return top + (bottom - top) * ty;
}

/// Film grain (`stylize::grain`). K: amount, 1 / cell, frame, color (1).
@compute @workgroup_size(16, 16)
fn fx_grain(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let l = clamp(luma709(c), 0.0, 1.0);
    let k = pf(K) * 0.16 * (0.35 + 2.6 * l * (1.0 - l));
    let inv = pf(K + 1u);
    let frame = pu(K + 2u);
    let mono = grain_noise(x, y, inv, frame, 0u);
    var n = vec3<f32>(mono);
    if (pf(K + 3u) > 0.5) {
        n = vec3<f32>(mono, grain_noise(x, y, inv, frame, 1u), grain_noise(x, y, inv, frame, 2u));
    }
    img_out[i] = premul(c + k * n, p.a);
}

fn damage_mark(c: vec3<f32>, m: f32, strength: f32) -> vec3<f32> {
    var goal = 0.02;
    if (strength > 0.0) { goal = 1.0; }
    return c + (vec3<f32>(goal) - c) * (m * abs(strength));
}

/// Damaged film (`stylize::Damage`). K: offset x, y, gain, number of scratches, of specks;
/// T: the scratches (x, half width, strength), then the specks (x, y, radius, strength).
@compute @workgroup_size(16, 16)
fn fx_damage(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let p = sample_a_mirror(x - pf(K), y - pf(K + 1u));
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    var c = straight(p) * pf(K + 2u);
    let ns = pu(K + 3u);
    let nd = pu(K + 4u);
    for (var j = 0u; j < ns; j++) {
        let t = clamp(1.0 - abs(x - T[3u * j]) / T[3u * j + 1u], 0.0, 1.0);
        c = damage_mark(c, t * t, T[3u * j + 2u]);
    }
    for (var j = 0u; j < nd; j++) {
        let o = 3u * ns + 4u * j;
        let ddx = x - T[o];
        let ddy = y - T[o + 1u];
        let d = sqrt(ddx * ddx + ddy * ddy) / T[o + 2u];
        c = damage_mark(c, smooth01(clamp(1.0 - d, 0.0, 1.0)), T[o + 3u]);
    }
    img_out[i] = premul(c, p.a);
}

fn yiq(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        0.299 * c.r + 0.587 * c.g + 0.114 * c.b,
        0.596 * c.r - 0.274 * c.g - 0.322 * c.b,
        0.211 * c.r - 0.523 * c.g + 0.312 * c.b,
    );
}

fn from_yiq(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(c.x + 0.956 * c.y + 0.621 * c.z, c.x - 0.272 * c.y - 0.647 * c.z, c.x - 1.106 * c.y + 1.703 * c.z);
}

/// VHS tape (`stylize::vhs`). K: line jitter, color bleed, its samples, wear, noise, tracking
/// band (y, half height, shift), frame, render scale.
@compute @workgroup_size(16, 16)
fn fx_vhs(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let frame = pu(K + 8u);
    let bleed = pf(K + 1u);
    let taps = pu(K + 2u);
    let wear = pf(K + 3u);
    let noise = pf(K + 4u);
    let band = clamp(1.0 - abs(y - pf(K + 5u)) / pf(K + 6u), 0.0, 1.0);
    let shift = (unit(hash3(id.y, frame, 31u)) - 0.5) * 2.0 * pf(K) + band * pf(K + 7u) * (0.3 + 0.7 * unit(hash3(id.y, frame, 37u)));
    let sx = x + shift;
    let center = sample_a_mirror(sx, y);
    var acc = vec4<f32>(0.0);
    for (var j = 0u; j < taps; j++) {
        var o = 0.0;
        if (taps > 1u) { o = bleed * f32(j) / f32(taps - 1u); }
        acc = acc + sample_a_mirror(sx - o, y);
    }
    let chroma = yiq(straight(acc * (1.0 / f32(taps))));
    let lum = yiq(straight(center)).x;
    var l = lum + (0.06 + 0.88 * lum - lum) * wear;
    l = l + (unit(hash3(id.x, id.y, frame * 3u + 1u)) - 0.5) * noise * 0.25 * (1.0 + 3.0 * band) * min(pf(K + 9u), 1.0);
    if (unit(hash3(id.y, frame, 41u)) < noise * 0.015) {
        let start = unit(hash3(id.y, frame, 43u)) * f32(a_w());
        let len = (20.0 + 60.0 * unit(hash3(id.y, frame, 47u))) * pf(K + 9u);
        if (x >= start && x < start + len) {
            l = l + (1.0 - l) * 0.7 * (1.0 - (x - start) / len);
        }
    }
    if (center.a <= 1e-6) { img_out[i] = center; return; }
    let sat = 1.0 - 0.25 * wear;
    img_out[i] = premul(from_yiq(vec3<f32>(l, chroma.y * sat, chroma.z * sat)), center.a);
}

/// Digital glitch (`stylize::Tear`). K: number of bands, of blocks, color split; T: the bands
/// (y0, y1, shift, split), then the blocks (x0, y0, x1, y1, dx, dy).
@compute @workgroup_size(16, 16)
fn fx_glitch(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let nb = pu(K);
    let nr = pu(K + 1u);
    var ox = 0.0;
    var oy = 0.0;
    var split = pf(K + 2u);
    for (var j = 0u; j < nb; j++) {
        let o = 4u * j;
        if (y >= T[o] && y < T[o + 1u]) {
            ox = T[o + 2u];
            split = T[o + 3u];
        }
    }
    for (var j = 0u; j < nr; j++) {
        let o = 4u * nb + 6u * j;
        if (x >= T[o] && x < T[o + 2u] && y >= T[o + 1u] && y < T[o + 3u]) {
            ox = ox + T[o + 4u];
            oy = oy + T[o + 5u];
        }
    }
    let sx = x + ox;
    let sy = y + oy;
    let r = sample_a_mirror(sx + split, sy);
    let g = sample_a_mirror(sx, sy);
    let b = sample_a_mirror(sx - split, sy);
    img_out[id.y * out_w() + id.x] = vec4<f32>(r.r, g.g, b.b, max(max(r.a, g.a), b.a));
}

/// Posterize (`stylize::posterize`). K: levels.
@compute @workgroup_size(16, 16)
fn fx_posterize(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let n = pf(K) - 1.0;
    let c = straight(p);
    img_out[i] = premul(vec3<f32>(soft_round(c.r * n) / n, soft_round(c.g * n) / n, soft_round(c.b * n) / n), p.a);
}

fn sobel_l(x: f32, y: f32) -> f32 { return luma709(sample_a_mirror(x, y).rgb); }

/// Sobel gradient of the luminance, neighbors `d` pixels away (`stylize::sobel`).
fn sobel(x: f32, y: f32, d: f32) -> vec2<f32> {
    let l00 = sobel_l(x - d, y - d);
    let l10 = sobel_l(x, y - d);
    let l20 = sobel_l(x + d, y - d);
    let l01 = sobel_l(x - d, y);
    let l21 = sobel_l(x + d, y);
    let l02 = sobel_l(x - d, y + d);
    let l12 = sobel_l(x, y + d);
    let l22 = sobel_l(x + d, y + d);
    let gx = (l20 + 2.0 * l21 + l22) - (l00 + 2.0 * l01 + l02);
    let gy = (l02 + 2.0 * l12 + l22) - (l00 + 2.0 * l10 + l20);
    return vec2<f32>(gx / 4.0, gy / 4.0);
}

/// Cartoon on a softened picture (`stylize::cartoon`). K: levels, outlines, line width,
/// threshold.
@compute @workgroup_size(16, 16)
fn fx_cartoon(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let g = sobel(x, y, pf(K + 2u));
    let th = pf(K + 3u);
    let edge = smooth01(clamp((sqrt(g.x * g.x + g.y * g.y) - 0.5 * th) / (0.5 * th + 0.02), 0.0, 1.0));
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c0 = straight(p);
    let n = pf(K) - 1.0;
    let l = luma709(c0);
    let flat = soft_round(l * n) / n;
    let c1 = c0 * ((flat + 0.03) / (l + 0.03));
    let y1 = luma709(c1);
    img_out[i] = premul((vec3<f32>(y1) + (c1 - vec3<f32>(y1)) * 1.25) * (1.0 - pf(K + 1u) * edge), p.a);
}

/// Find edges (`stylize::edges`). K: look (0 neon, 1 pencil, 2 emboss), strength, line width.
@compute @workgroup_size(16, 16)
fn fx_edges(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let g = sobel(f32(id.x) + 0.5, f32(id.y) + 0.5, pf(K + 2u));
    let strength = pf(K + 1u);
    let m = clamp(sqrt(g.x * g.x + g.y * g.y) * strength * 2.0, 0.0, 1.0);
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    var o: vec3<f32>;
    switch pu(K) {
        case 0u: {
            let top = max(max(max(c.r, c.g), c.b), 0.2);
            o = c / top * m;
        }
        case 1u: {
            let v = 1.0 - 0.9 * m;
            o = vec3<f32>(0.96 * v, 0.95 * v, 0.92 * v);
        }
        default: {
            o = vec3<f32>(0.5 + (g.x + g.y) * 0.35 * strength);
        }
    }
    img_out[i] = premul(o, p.a);
}

/// To linear light (K: 0) or back to the display curve (K: 1), straight colors
/// (`optics::to_linear`, `optics::to_display`).
@compute @workgroup_size(16, 16)
fn fx_linear(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    var d: vec3<f32>;
    if (pu(K) == 0u) {
        d = vec3<f32>(display_decode(c.r), display_decode(c.g), display_decode(c.b));
    } else {
        d = vec3<f32>(display_encode(c.r), display_encode(c.g), display_encode(c.b));
    }
    img_out[i] = premul(d, p.a);
}

/// Highlights brought up before a lens blur (`optics::lift_highlights`). K: threshold, gain.
@compute @workgroup_size(16, 16)
fn fx_highlights(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let w = clamp((luma709(p.rgb) - pf(K)) / max(1.0 - pf(K), 1e-3), 0.0, 1.0);
    img_out[i] = vec4<f32>(p.rgb * (1.0 + pf(K + 1u) * w * w), p.a);
}

/// Lens blur: the average of K offsets (x, y in `T`) around the pixel, mirror image outside
/// (`optics::bokeh`).
@compute @workgroup_size(16, 16)
fn fx_bokeh(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let n = pu(K);
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    var acc = vec4<f32>(0.0);
    for (var j = 0u; j < n; j++) {
        acc = acc + sample_a_mirror(x + T[2u * j], y + T[2u * j + 1u]);
    }
    img_out[id.y * out_w() + id.x] = acc * (1.0 / f32(max(n, 1u)));
}

/// Tilt-shift: blurred level `img_b` (K: 1 to 3) laid over `img_a` where the blur reaches it.
/// K+1..K+7: focus line (x, y, sine, cosine), half band, feather (`optics::tilt_level`).
@compute @workgroup_size(16, 16)
fn fx_tilt(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    let d = abs(-(x - pf(K + 1u)) * pf(K + 3u) + (y - pf(K + 2u)) * pf(K + 4u));
    let m = clamp((d - pf(K + 5u)) / pf(K + 6u), 0.0, 1.0);
    let t = clamp(3.0 * m - (pf(K) - 1.0), 0.0, 1.0);
    img_out[i] = lerp4(img_a[i], img_b[i], t);
}

/// The light above a threshold with a soft knee, no alpha (`optics::bright_part`). K: threshold,
/// knee.
@compute @workgroup_size(16, 16)
fn fx_bright(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let l = luma709(p.rgb);
    let th = pf(K);
    let knee = pf(K + 1u);
    var soft = clamp(l - th + knee, 0.0, 2.0 * knee);
    soft = soft * soft / (4.0 * knee + 1e-5);
    let k = max(soft, l - th) / max(l, 1e-5);
    img_out[i] = vec4<f32>(p.rgb * k, 0.0);
}

/// `img_a` + `img_b` × K (per channel), alpha of `img_a` (`optics::accumulate`).
@compute @workgroup_size(16, 16)
fn fx_accumulate(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    img_out[i] = vec4<f32>(p.rgb + img_b[i].rgb * p3(K), p.a);
}

/// Chromatic aberration (`optics::Fringe`). K: radial (1) or shift, center x, y, scale k, shift
/// x, y.
@compute @workgroup_size(16, 16)
fn fx_chromatic(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x = f32(id.x) + 0.5;
    let y = f32(id.y) + 0.5;
    var red: vec2<f32>;
    var blue: vec2<f32>;
    if (pu(K) == 1u) {
        let c = vec2<f32>(pf(K + 1u), pf(K + 2u));
        let d = vec2<f32>(x, y) - c;
        red = c + d * (1.0 + pf(K + 3u));
        blue = c + d * (1.0 - pf(K + 3u));
    } else {
        let o = vec2<f32>(pf(K + 4u), pf(K + 5u));
        red = vec2<f32>(x, y) + o;
        blue = vec2<f32>(x, y) - o;
    }
    let r = sample_a_mirror(red.x, red.y);
    let g = img_a[i];
    let b = sample_a_mirror(blue.x, blue.y);
    img_out[i] = vec4<f32>(r.r, g.g, b.b, max(max(r.a, g.a), b.a));
}

/// Lens flare (`optics::LensFlare`). K: light x, y, frame height, number of ghosts, tint (3);
/// T: the ghosts (`flare_light`).
@compute @workgroup_size(16, 16)
fn fx_flare(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let k = flare_light(f32(id.x) + 0.5, f32(id.y) + 0.5, pf(K + 2u), pf(K), pf(K + 1u), pu(K + 3u), p3(K + 4u));
    img_out[i] = expose(img_a[i], vec3<f32>(1.0) - exp(-k));
}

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
        c[k] = min(fpow(max(rgb[k] * g * tint[k] + o, 0.0), inv_gamma), 65504.0);
    }
    let y = luma709(c);
    img_out[i] = premul(y + (c - y) * sat, p.a);
}

/// Keying and compositing (`keying.rs`): planes made from the picture, grown or shrunk, then put
/// back with it.

/// Channel `i` of a color (red, green or blue), picked without indexing (not every GPU compiler
/// takes a vector index known only when running).
fn channel(c: vec3<f32>, i: u32) -> f32 {
    return select(select(c.b, c.g, i == 1u), c.r, i == 0u);
}

/// How far the key's main channel stands above the two others in `c`.
fn key_excess(c: vec3<f32>) -> f32 {
    return channel(c, pu(K)) - max(channel(c, pu(K + 1u)), channel(c, pu(K + 2u)));
}

/// Chroma key, 1: the matte (`keying::Chroma`). K: main channel, the two others, reach, low,
/// high.
@compute @workgroup_size(16, 16)
fn fx_key_matte(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let s = key_excess(straight(img_a[i])) / pf(K + 3u);
    let v = 1.0 - clamp((s - pf(K + 4u)) / (pf(K + 5u) - pf(K + 4u)), 0.0, 1.0);
    img_out[i] = vec4<f32>(v);
}

/// Chroma key, 2: the spill taken off, the matte applied (B), or the matte shown. K: main
/// channel, the two others, spill, luminance weight of the main channel, show the matte.
@compute @workgroup_size(16, 16)
fn fx_key_apply(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let m = img_b[i].a;
    if (pf(K + 5u) > 0.5) {
        let v = m * p.a;
        img_out[i] = vec4<f32>(v, v, v, 1.0);
        return;
    }
    let c = straight(p);
    let main = pu(K);
    let excess = max(key_excess(c), 0.0) * pf(K + 3u);
    let one = vec3<f32>(select(0.0, 1.0, main == 0u), select(0.0, 1.0, main == 1u), select(0.0, 1.0, main == 2u));
    img_out[i] = premul(c - one * excess + vec3<f32>(excess * pf(K + 4u)), p.a * m);
}

/// The plane's value at (x, y), turned over when shrinking (`keying::spread_pass`).
fn spread_at(x: i32, y: i32, grow: bool) -> f32 {
    let v = get_a_clamped(x, y).a;
    if (grow) { return v; }
    return 1.0 - v;
}

/// Grows (or shrinks) a plane along one line, or by a fraction of a pixel (`keying::spread_pass`).
/// K: step x, y (0, 0: the fraction), steps, grow (1) or shrink (0).
@compute @workgroup_size(16, 16)
fn fx_spread(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let dx = i32(pf(K));
    let dy = i32(pf(K + 1u));
    let steps = pf(K + 2u);
    let grow = pf(K + 3u) > 0.5;
    let x = i32(id.x);
    let y = i32(id.y);
    var v = spread_at(x, y, grow);
    if (dx == 0 && dy == 0) {
        let near = max(max(spread_at(x - 1, y, grow), spread_at(x + 1, y, grow)), max(spread_at(x, y - 1, grow), spread_at(x, y + 1, grow)));
        v = max(v, steps * near);
    } else {
        for (var s = 1; s <= i32(steps); s = s + 1) {
            v = max(max(v, spread_at(x + dx * s, y + dy * s, grow)), spread_at(x - dx * s, y - dy * s, grow));
        }
    }
    if (!grow) { v = 1.0 - v; }
    img_out[i] = vec4<f32>(v);
}

/// The picture's alpha, moved (drop shadow) or not (stroke). K: offset x, y in pixels.
@compute @workgroup_size(16, 16)
fn fx_alpha_at(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let v = sample_a(f32(id.x) + 0.5 - pf(K), f32(id.y) + 0.5 - pf(K + 1u)).a;
    img_out[i] = vec4<f32>(v);
}

/// A layer of one color shaped by the plane (B), laid under the picture. K: straight color, then
/// its strength.
@compute @workgroup_size(16, 16)
fn fx_under(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let a = pf(K + 3u) * img_b[i].a;
    img_out[i] = p + vec4<f32>(p3(K) * a, a) * (1.0 - p.a);
}

/// Luma key (`keying::luma_matte`). K: remove the bright areas (1) or the dark ones, amount,
/// softness.
@compute @workgroup_size(16, 16)
fn fx_luma_key(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let l = dot(straight(p), vec3<f32>(0.2126, 0.7152, 0.0722));
    var over = l - pf(K + 1u);
    if (pf(K) > 0.5) { over = 1.0 - pf(K + 1u) - l; }
    img_out[i] = p * clamp(over / pf(K + 2u), 0.0, 1.0);
}

/// Crop with rounded corners (`keying::crop_cover`). K: left, top, right, bottom, radius, width of
/// the edges' ramp.
@compute @workgroup_size(16, 16)
fn fx_crop(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let x0 = pf(K);
    let y0 = pf(K + 1u);
    let x1 = pf(K + 2u);
    let y1 = pf(K + 3u);
    let r = pf(K + 4u);
    if (x1 <= x0 || y1 <= y0) { img_out[i] = vec4<f32>(0.0); return; }
    let qx = abs(f32(id.x) + 0.5 - (x0 + x1) / 2.0) - (x1 - x0) / 2.0 + r;
    let qy = abs(f32(id.y) + 0.5 - (y0 + y1) / 2.0) - (y1 - y0) / 2.0 + r;
    let d = sqrt(max(qx, 0.0) * max(qx, 0.0) + max(qy, 0.0) * max(qy, 0.0)) + min(max(qx, qy), 0.0) - r;
    img_out[i] = img_a[i] * clamp(0.5 - d / pf(K + 5u), 0.0, 1.0);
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
