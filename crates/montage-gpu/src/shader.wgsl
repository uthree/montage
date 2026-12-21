struct LayerUniforms {
    canvas_size: vec2<f32>,
    draw_size: vec2<f32>,
    translate: vec2<f32>,
    scale: vec2<f32>,
    rotation_rad: f32,
    opacity: f32,
    brightness: f32,
    contrast: f32,
    saturation: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
    // [left, top, right, bottom] normalized 0.0..0.49
    crop: vec4<f32>,
    // [corner_radius (0..0.5), mosaic_size (px), blur_radius (px), chroma_enabled (0/1)]
    effect_params: vec4<f32>,
    // [key_r, key_g, key_b, similarity]
    chroma_color: vec4<f32>,
    // [tex_width, tex_height, smoothness, 0.0]
    tex_and_chroma: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: LayerUniforms;
@group(0) @binding(1) var layer_tex: texture_2d<f32>;
@group(0) @binding(2) var layer_sampler: sampler;

struct VertexOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VertexOut {
    var quad_pos = array<vec2<f32>, 6>(
        vec2<f32>(-0.5, -0.5),
        vec2<f32>( 0.5, -0.5),
        vec2<f32>( 0.5,  0.5),
        vec2<f32>(-0.5, -0.5),
        vec2<f32>( 0.5,  0.5),
        vec2<f32>(-0.5,  0.5),
    );
    var quad_uv = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );

    let local = quad_pos[idx] * u.draw_size * u.scale;
    let c = cos(u.rotation_rad);
    let s = sin(u.rotation_rad);
    let rotated = vec2<f32>(
        local.x * c - local.y * s,
        local.x * s + local.y * c,
    );
    let screen = rotated + u.translate;
    let ndc = vec2<f32>(
        (screen.x / u.canvas_size.x) * 2.0,
        -(screen.y / u.canvas_size.y) * 2.0,
    );

    var out: VertexOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = quad_uv[idx];
    return out;
}

fn rgb_to_cbcr(c: vec3<f32>) -> vec2<f32> {
    let cb = -0.168736 * c.r - 0.331264 * c.g + 0.5 * c.b;
    let cr =  0.5 * c.r - 0.418688 * c.g - 0.081312 * c.b;
    return vec2<f32>(cb, cr);
}

fn sd_rounded_box(p: vec2<f32>, b: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - b + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let crop_l = clamp(u.crop.x, 0.0, 0.49);
    let crop_t = clamp(u.crop.y, 0.0, 0.49);
    let crop_r = clamp(u.crop.z, 0.0, 0.49);
    let crop_b = clamp(u.crop.w, 0.0, 0.49);

    // 1. Edge crop
    if (in.uv.x < crop_l || in.uv.x > 1.0 - crop_r || in.uv.y < crop_t || in.uv.y > 1.0 - crop_b) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }

    // 2. Rounded-rectangle SDF mask over the cropped region
    var mask_alpha = 1.0;
    let corner_frac = clamp(u.effect_params.x, 0.0, 0.5);
    if (corner_frac > 0.001) {
        let vis_w = max(1.0 - crop_l - crop_r, 0.001);
        let vis_h = max(1.0 - crop_t - crop_b, 0.001);
        let box_px = vec2<f32>(vis_w, vis_h) * u.draw_size * abs(u.scale);
        let local_uv = vec2<f32>((in.uv.x - crop_l) / vis_w, (in.uv.y - crop_t) / vis_h);
        let p = (local_uv - vec2<f32>(0.5)) * box_px;
        let radius = corner_frac * min(box_px.x, box_px.y);
        let d = sd_rounded_box(p, box_px * 0.5, radius);
        mask_alpha = 1.0 - smoothstep(-1.0, 1.0, d);
    }

    // 3. Mosaic pixelation
    let tex_size = max(u.tex_and_chroma.xy, vec2<f32>(1.0));
    var sample_uv = in.uv;
    let mosaic_px = u.effect_params.y;
    if (mosaic_px >= 2.0) {
        let cell = vec2<f32>(mosaic_px) / tex_size;
        sample_uv = (floor(sample_uv / cell) + vec2<f32>(0.5)) * cell;
        sample_uv = clamp(sample_uv, vec2<f32>(0.001), vec2<f32>(0.999));
    }

    // 4. Optional 9-tap Gaussian-weighted blur
    var texel: vec4<f32>;
    let blur_px = u.effect_params.z;
    if (blur_px >= 0.5) {
        let step_uv = vec2<f32>(blur_px) / tex_size;
        let c0 = textureSample(layer_tex, layer_sampler, sample_uv) * 0.25;
        let c1 = textureSample(layer_tex, layer_sampler, sample_uv + vec2<f32>( step_uv.x, 0.0)) * 0.125;
        let c2 = textureSample(layer_tex, layer_sampler, sample_uv + vec2<f32>(-step_uv.x, 0.0)) * 0.125;
        let c3 = textureSample(layer_tex, layer_sampler, sample_uv + vec2<f32>(0.0,  step_uv.y)) * 0.125;
        let c4 = textureSample(layer_tex, layer_sampler, sample_uv + vec2<f32>(0.0, -step_uv.y)) * 0.125;
        let c5 = textureSample(layer_tex, layer_sampler, sample_uv + vec2<f32>( step_uv.x,  step_uv.y)) * 0.0625;
        let c6 = textureSample(layer_tex, layer_sampler, sample_uv + vec2<f32>(-step_uv.x,  step_uv.y)) * 0.0625;
        let c7 = textureSample(layer_tex, layer_sampler, sample_uv + vec2<f32>( step_uv.x, -step_uv.y)) * 0.0625;
        let c8 = textureSample(layer_tex, layer_sampler, sample_uv + vec2<f32>(-step_uv.x, -step_uv.y)) * 0.0625;
        texel = c0 + c1 + c2 + c3 + c4 + c5 + c6 + c7 + c8;
    } else {
        texel = textureSample(layer_tex, layer_sampler, sample_uv);
    }

    // 5. Chroma key (YCbCr distance + gentle spill suppression)
    var rgb = texel.rgb;
    var alpha = texel.a * u.opacity * mask_alpha;
    if (u.effect_params.w > 0.5) {
        let key_cbcr = rgb_to_cbcr(u.chroma_color.rgb);
        let px_cbcr = rgb_to_cbcr(rgb);
        let dist = length(px_cbcr - key_cbcr);
        let sim = u.chroma_color.w;
        let smooth_w = max(u.tex_and_chroma.z, 0.005);
        let key_alpha = smoothstep(sim, sim + smooth_w, dist);
        alpha = alpha * key_alpha;
        let luma_pre = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
        rgb = mix(vec3<f32>(luma_pre), rgb, clamp(key_alpha * 1.25, 0.0, 1.0));
    }

    // 6. Basic color grading
    rgb = rgb + vec3<f32>(u.brightness);
    rgb = (rgb - vec3<f32>(0.5)) * u.contrast + vec3<f32>(0.5);
    let luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    rgb = mix(vec3<f32>(luma), rgb, u.saturation);
    rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(rgb, clamp(alpha, 0.0, 1.0));
}
