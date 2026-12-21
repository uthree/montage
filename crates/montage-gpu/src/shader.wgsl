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

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    let texel = textureSample(layer_tex, layer_sampler, in.uv);
    var rgb = texel.rgb + vec3<f32>(u.brightness);
    rgb = (rgb - vec3<f32>(0.5)) * u.contrast + vec3<f32>(0.5);
    let luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    rgb = mix(vec3<f32>(luma), rgb, u.saturation);
    rgb = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let alpha = clamp(texel.a * u.opacity, 0.0, 1.0);
    return vec4<f32>(rgb, alpha);
}
