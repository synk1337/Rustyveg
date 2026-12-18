// Rustyveg — passes de rendu : réduction, Pan/Crop, fondus, transitions, composition, effets.
// Chaque passe reproduit la fonction CPU de même nom (voir les commentaires).

// --- Image -----------------------------------------------------------------------------------

/// `Frame::downscale` : moyenne de zone.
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

/// `pancrop::render_rect` : le cadre posé dans la sortie, suréchantillonné n × n.
/// K : sx, sy, sin, cos, centre x, centre y, n.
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

/// Opacité (fondus) et moyenne : tous les canaux × K.
@compute @workgroup_size(16, 16)
fn gain(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_a[i] * pf(K);
}

/// Somme de deux images (flou de mouvement).
@compute @workgroup_size(16, 16)
fn add(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    img_out[i] = img_a[i] + img_b[i];
}

/// Remplit la sortie d'une couleur (K..K+4).
@compute @workgroup_size(16, 16)
fn fill(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    img_out[id.y * out_w() + id.x] = p4(K);
}

/// Avant / après : les colonnes à gauche de K viennent de `img_a`, les autres de `img_b`.
@compute @workgroup_size(16, 16)
fn split(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    if (id.x < pu(K)) { img_out[i] = img_a[i]; } else { img_out[i] = img_b[i]; }
}

/// `render_video::composite` : la couche `img_a` (opacité K, mode K+1) sur la sortie, en place.
/// Modes : 0 source alpha, 1 addition, 2 produit, 3 écran.
@compute @workgroup_size(16, 16)
fn composite(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let mode = pu(K + 1u);
    let s = img_a[i] * pf(K);
    if (s.a <= 0.0 && mode != 1u) { return; }
    let d = img_out[i];
    var r: vec4<f32>;
    switch mode {
        case 1u: { r = vec4<f32>(d.rgb + s.rgb, d.a); }
        case 2u: { r = vec4<f32>(s.rgb * d.rgb + d.rgb * (1.0 - s.a), d.a); }
        case 3u: { r = vec4<f32>(s.rgb + d.rgb - s.rgb * d.rgb, d.a); }
        default: { r = over(s, d); }
    }
    img_out[i] = r;
}

// --- Transitions (`transition::Transition::apply`) -------------------------------------------
// K : genre, avancement p, puis les réglages du genre.
// 0 fondu enchaîné ; 1 par une couleur (K+2..K+6) ; 2 volet linéaire (sinus, cosinus de l'angle, adoucissement) ;
// 3 iris (adoucissement) ; 4 horloge (adoucissement) ; 5 poussée (dx, dy) ; 6 zoom (intensité, échantillons).

fn mask_mix(i: u32, m0: f32) -> vec4<f32> {
    let a = img_a[i];
    let m = smooth01(clamp(m0, 0.0, 1.0));
    if (m > 0.0) { return lerp4(a, img_b[i], m); }
    return a;
}

fn radial_a(zoom: f32, blur: f32, n: u32, x: f32, y: f32) -> vec4<f32> {
    let cx = f32(out_w()) / 2.0;
    let cy = f32(out_h()) / 2.0;
    var acc = vec4<f32>(0.0);
    for (var k = 0u; k < n; k++) {
        let z = zoom * (1.0 + blur * f32(k) / f32(n));
        acc = acc + sample_a(cx + (x - cx) / z, cy + (y - cy) / z);
    }
    return acc * (1.0 / f32(n));
}

fn radial_b(zoom: f32, blur: f32, n: u32, x: f32, y: f32) -> vec4<f32> {
    let cx = f32(out_w()) / 2.0;
    let cy = f32(out_h()) / 2.0;
    var acc = vec4<f32>(0.0);
    for (var k = 0u; k < n; k++) {
        let z = zoom * (1.0 + blur * f32(k) / f32(n));
        acc = acc + sample_b(cx + (x - cx) / z, cy + (y - cy) / z);
    }
    return acc * (1.0 / f32(n));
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
            let aspect = wf / hf;
            let reach = 0.5 * (abs(cs) * aspect + abs(sn));
            let f = max(pf(K + 4u), 1e-4);
            let edge = -reach - f / 2.0 + p * (2.0 * reach + f);
            let u = (x / wf - 0.5) * aspect;
            let v = y / hf - 0.5;
            r = mask_mix(i, (edge - (u * cs + v * sn)) / f + 0.5);
        }
        case 3u: {
            let f = max(pf(K + 2u), 1e-4);
            let radius = -f / 2.0 + p * (1.0 + f);
            let half_diag = sqrt(wf * wf + hf * hf) / 2.0;
            let d = sqrt((x - wf / 2.0) * (x - wf / 2.0) + (y - hf / 2.0) * (y - hf / 2.0)) / half_diag;
            r = mask_mix(i, (radius - d) / f + 0.5);
        }
        case 4u: {
            let f = max(pf(K + 2u), 1e-4);
            let sweep = -f / 2.0 + p * (1.0 + f);
            let t = atan2(x - wf / 2.0, hf / 2.0 - y) / 6.2831855;
            let turn = t - floor(t);
            r = mask_mix(i, (sweep - turn) / f + 0.5);
        }
        case 5u: {
            let dx = pf(K + 2u);
            let dy = pf(K + 3u);
            let e = smooth01(p);
            let ca = sample_a(x - dx * e, y - dy * e);
            let cb = sample_b(x - dx * (e - 1.0), y - dy * (e - 1.0));
            r = over(cb, ca);
        }
        case 6u: {
            let amount = pf(K + 2u);
            let n = max(pu(K + 3u), 1u);
            let za = 1.0 + amount * smooth01(p);
            let zb = 1.0 + amount * (1.0 - smooth01(p));
            let m = clamp((p - 0.5) * 4.0 + 0.5, 0.0, 1.0);
            let blur = 0.25 * amount * sin(p * 3.1415927);
            if (m <= 0.0) {
                r = radial_a(za, blur, n, x, y);
            } else if (m >= 1.0) {
                r = radial_b(zb, blur, n, x, y);
            } else {
                r = lerp4(radial_a(za, blur, n, x, y), radial_b(zb, blur, n, x, y), m);
            }
        }
        default: { r = lerp4(img_a[i], img_b[i], p); }
    }
    img_out[i] = r;
}

// --- Effets vidéo (`fx`) ---------------------------------------------------------------------

/// Couleur droite c' = M·c + o (luminosité et contraste, noir et blanc, sépia, négatif).
/// K..K+9 : M ligne par ligne ; K+9..K+12 : o.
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

/// Correcteur colorimétrique. K : saturation, 1 / gamma, gain, décalage, teinte (3).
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
        c[k] = fpow(max(rgb[k] * g * tint[k] + o, 0.0), inv_gamma);
    }
    let y = luma709(c);
    img_out[i] = premul(y + (c - y) * sat, p.a);
}

/// Incrustation chromatique. K : clé (cb, cr), tolérance, douceur.
@compute @workgroup_size(16, 16)
fn fx_chroma_key(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    if (p.a <= 1e-6) { img_out[i] = p; return; }
    let c = straight(p);
    let y = luma709(c);
    let cb = (c.b - y) * 0.5389;
    let cr = (c.r - y) * 0.6350;
    let d = sqrt((cb - pf(K)) * (cb - pf(K)) + (cr - pf(K + 1u)) * (cr - pf(K + 1u)));
    img_out[i] = p * clamp((d - pf(K + 2u)) / pf(K + 3u), 0.0, 1.0);
}

/// Vignettage. K : intensité, rayon, douceur.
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

/// Flou gaussien, une direction (K : 0 horizontal, 1 vertical ; K+1 : rayon) ; poids dans `T`.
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

/// Netteté : a + (a − flou) × K, alpha de a.
@compute @workgroup_size(16, 16)
fn fx_sharpen(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let r = p + (p + img_b[i] * -1.0) * pf(K);
    img_out[i] = vec4<f32>(r.rgb, p.a);
}

/// Lueur, 1 : les hautes lumières (seuil K), alpha nul.
@compute @workgroup_size(16, 16)
fn fx_glow_bright(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let c = img_a[i];
    let th = pf(K);
    img_out[i] = vec4<f32>(max(c.rgb - th * c.a, vec3<f32>(0.0)) / (1.0 - th), 0.0);
}

/// Lueur, 2 : a + halo × K (couleur seulement).
@compute @workgroup_size(16, 16)
fn fx_glow_add(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let i = id.y * out_w() + id.x;
    let p = img_a[i];
    let h = img_b[i];
    img_out[i] = vec4<f32>(p.r + h.r * pf(K), p.g + h.g * pf(K), p.b + h.b * pf(K), p.a);
}

/// Pixelliser, 1 : la moyenne de chaque bloc (sortie : une valeur par bloc ; K : taille).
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

/// Pixelliser, 2 : chaque pixel prend la moyenne de son bloc (`img_b` : les blocs, K : taille).
@compute @workgroup_size(16, 16)
fn fx_pixelate_fill(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!pixel_index(id)) { return; }
    let size = pu(K);
    img_out[id.y * out_w() + id.x] = img_b[(id.y / size) * b_w() + id.x / size];
}

/// Tremblement : rééchantillonnage décalé et tourné, bords étendus. K : dx, dy, sin, cos.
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
