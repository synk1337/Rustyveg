// Rustyveg — the windows that limit an effect or a correction layer (port of `window::MaskOp`).

/// Signed distance to the polygon of `n` vertices stored in `T` from `base`, negative inside
/// (`window::polygon_distance`).
fn mask_polygon(base: u32, n: u32, p: vec2<f32>) -> f32 {
    if (n < 3u) { return 1.0; }
    let v0 = vec2<f32>(T[base], T[base + 1u]);
    var d = dot(p - v0, p - v0);
    var s = 1.0;
    var j = n - 1u;
    for (var i = 0u; i < n; i = i + 1u) {
        let vi = vec2<f32>(T[base + 2u * i], T[base + 2u * i + 1u]);
        let vj = vec2<f32>(T[base + 2u * j], T[base + 2u * j + 1u]);
        let e = vj - vi;
        let w = p - vi;
        let k = clamp(dot(w, e) / max(dot(e, e), 1e-12), 0.0, 1.0);
        let b = w - e * k;
        d = min(d, dot(b, b));
        let c0 = p.y >= vi.y;
        let c1 = p.y < vj.y;
        let c2 = e.x * w.y > e.y * w.x;
        if ((c0 && c1 && c2) || (!c0 && !c1 && !c2)) { s = -s; }
        j = i;
    }
    return s * sqrt(d);
}

/// The weights of four neighbors for a place `t` of the way from the second to the third
/// (`outline::smooth_weights`).
fn cut_weights(t: f32) -> vec4<f32> {
    let s = 1.0 - t;
    return vec4<f32>(s * s * s, 4.0 - 6.0 * t * t + 3.0 * t * t * t, 4.0 - 6.0 * s * s + 3.0 * s * s * s, t * t * t) / 6.0;
}

/// How far a place of its picture (0..1) is from the outline of an object, whose distances at the
/// points of a grid are in `T` from `base` (`Figure::distance`).
fn cut_figure(base: u32, p: vec2<f32>) -> f32 {
    let q = p * 256.0 - 0.5;
    let whole = floor(q);
    let wx = cut_weights(q.x - whole.x);
    let wy = cut_weights(q.y - whole.y);
    var sum = 0.0;
    for (var j = 0; j < 4; j = j + 1) {
        let y = clamp(i32(whole.y) + j - 1, 0, 255);
        var row = 0.0;
        for (var i = 0; i < 4; i = i + 1) {
            row = row + wx[i] * T[base + u32(y * 256 + clamp(i32(whole.x) + i - 1, 0, 255))];
        }
        sum = sum + wy[j] * row;
    }
    return sum;
}

/// Weight (0..1) of the window packed in `T` from `base` (`MaskOp::pack`) at (u, v), in frame
/// heights from its center (`WindowOp::weight`).
fn mask_window(base: u32, u: f32, v: f32, size: f32) -> f32 {
    let kind = u32(T[base] + 0.5);
    // On a surface, in its own picture (`Back::apply`).
    let w = T[base + 18u] * u + T[base + 19u] * v + T[base + 20u];
    if (w <= 1e-4) { return T[base + 1u]; }
    let d0 = vec2<f32>((T[base + 12u] * u + T[base + 13u] * v + T[base + 14u]) / w - T[base + 2u], (T[base + 15u] * u + T[base + 16u] * v + T[base + 17u]) / w - T[base + 3u]);
    let pixel = size * (T[base + 21u] / (w * sqrt(w)));
    let sn = T[base + 6u];
    let cs = T[base + 7u];
    let l = vec2<f32>(d0.x * cs + d0.y * sn, -d0.x * sn + d0.y * cs);
    let a = T[base + 4u];
    let b = T[base + 5u];
    var d = l.x;
    if (kind == 1u) {
        let q = abs(l) - vec2<f32>(a, b);
        d = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0);
    } else if (kind == 0u) {
        let r = length(l / vec2<f32>(a, b));
        if (r < 1e-6) {
            d = -min(a, b);
        } else {
            let grad = length(l / vec2<f32>(a * a, b * b)) / r;
            d = (r - 1.0) / max(grad, 1e-6);
        }
    } else if (kind == 2u) {
        d = mask_polygon(base + 22u, u32(T[base + 9u] + 0.5), l);
    } else if (kind == 4u) {
        d = cut_figure(base + 22u, l / vec2<f32>(a, b) * 0.5 + 0.5) * 2.0 * b;
        // Nothing of it out of its picture.
        let out = length(max(abs(l) - abs(vec2<f32>(a, b)), vec2<f32>(0.0)));
        if (out > 0.0) { d = max(d, out); }
    }
    let soft = max(T[base + 8u], pixel);
    let m = 1.0 - smoothstep(-soft * 0.5, soft * 0.5, d - T[base + 11u]);
    return select(m, 1.0 - m, T[base + 1u] > 0.5);
}

/// Weight (0..1) at (u, v) of the mask of `n` windows packed in `T`, joined in order: added,
/// subtracted or intersected (`MaskOp::weight`).
fn mask_weight(n: u32, u: f32, v: f32, pixel: f32) -> f32 {
    var m = select(1.0, 0.0, T[10] < 0.5);
    var base = 0u;
    for (var k = 0u; k < n; k = k + 1u) {
        let w = mask_window(base, u, v, pixel);
        let join = T[base + 10u];
        if (join < 0.5) {
            m = max(m, w);
        } else if (join < 1.5) {
            m = min(m, 1.0 - w);
        } else {
            m = min(m, w);
        }
        base = base + 22u + 2u * u32(T[base + 9u] + 0.5);
    }
    return m;
}
