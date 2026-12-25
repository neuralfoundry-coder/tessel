// Every quad is one instance. Colors arrive sRGB-encoded.
//
// Text is always composited to look like blending in sRGB space (what Windows users are
// used to, and what egui does). On an sRGB target the hardware blends linearly, so the
// coverage is corrected per pixel to reach the same luminance.

struct Globals {
    viewport: vec2<f32>,
    srgb_target: f32,
    pad: f32,
};

@group(0) @binding(0) var<uniform> globals: Globals;
@group(0) @binding(1) var masks: texture_2d_array<f32>;
@group(0) @binding(2) var colors: texture_2d_array<f32>;

const SOLID: u32 = 0u;
const TEXT: u32 = 1u;
const SHAPE: u32 = 2u;
const COLOR: u32 = 3u;

struct VsOut {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) @interpolate(flat) kind_layer: vec2<u32>,
    @location(2) @interpolate(flat) fg: vec4<f32>,
    @location(3) @interpolate(flat) bg: vec4<f32>,
};

@vertex
fn vs_main(
    @builtin(vertex_index) vertex: u32,
    @location(0) pos: vec2<i32>,
    @location(1) size: vec2<u32>,
    @location(2) uv: vec2<u32>,
    @location(3) kind_layer: vec2<u32>,
    @location(4) fg: vec4<f32>,
    @location(5) bg: vec4<f32>,
) -> VsOut {
    let corner = vec2<f32>(f32(vertex & 1u), f32(vertex >> 1u)) * vec2<f32>(size);
    let p = (vec2<f32>(pos) + corner) / globals.viewport;
    var out: VsOut;
    out.position = vec4<f32>(p.x * 2.0 - 1.0, 1.0 - p.y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(uv) + corner;
    out.kind_layer = kind_layer;
    out.fg = fg;
    out.bg = bg;
    return out;
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    let hi = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, c / 12.92, c <= vec3<f32>(0.04045));
}

fn luminance(linear_rgb: vec3<f32>) -> f32 {
    return dot(linear_rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
}

// Coverage boost for thin stems: stronger for dark text, which antialiasing washes out.
fn enhance(coverage: f32, fg: vec3<f32>) -> f32 {
    let brightness = dot(fg, vec3<f32>(0.30, 0.59, 0.11));
    let k = mix(0.7, 0.3, smoothstep(0.35, 0.75, brightness));
    return coverage * (k + 1.0) / (coverage * k + 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let kind = in.kind_layer.x;
    let layer = i32(in.kind_layer.y);
    let texel = vec2<i32>(floor(in.uv));
    let srgb = globals.srgb_target > 0.5;

    if kind == COLOR {
        let c = textureLoad(colors, texel, layer, 0);
        let a = c.a * in.bg.a;
        if !srgb {
            return vec4<f32>(c.rgb * in.bg.a, a);
        }
        return vec4<f32>(to_linear(min(c.rgb / max(c.a, 0.004), vec3<f32>(1.0))) * a, a);
    }

    var a = in.fg.a;
    if kind != SOLID {
        a = textureLoad(masks, texel, layer, 0).r;
        if kind == TEXT {
            a = enhance(a, in.fg.rgb);
        }
        a = a * in.fg.a;
    }
    if !srgb {
        return vec4<f32>(in.fg.rgb * a, a);
    }
    let fg = to_linear(in.fg.rgb);
    if kind != SOLID && a > 0.0 && a < 1.0 {
        let l_fg = luminance(fg);
        let l_bg = luminance(to_linear(in.bg.rgb));
        if abs(l_fg - l_bg) > 0.005 {
            let l = luminance(to_linear(mix(in.bg.rgb, in.fg.rgb, a)));
            a = clamp((l - l_bg) / (l_fg - l_bg), 0.0, 1.0);
        }
    }
    return vec4<f32>(fg * a, a);
}