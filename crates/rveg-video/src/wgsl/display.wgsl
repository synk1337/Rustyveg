// Rustyveg — conversion d'une image rendue en pixels 8 bits pour l'écran de l'éditeur
// (portage de `preview::display_rgb` et du signal HDR des oscilloscopes).
//
// Paramètres : 0 largeur, 1 hauteur, 2 mode (0 SDR, 1 aperçu HDR, 2 signal HDR), 3 étendue de
// l'aperçu HDR, 4 valeur de la crête. Sortie : un mot par pixel, octets R, V, B, 255. Mode 2 :
// `T` contient la table du signal (2048 valeurs de 0 à 255).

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

/// `Hdr::to_sdr` : hautes lumières ramenées en douceur sous 1,0.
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
