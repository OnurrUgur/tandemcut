// The GPU compositor's shaders (#22, D3): the CPU rule of `compose.rs`, step for step, in `f32`.
// Values are BT.709 limited-range Y'CbCr code values (0 to 255); luma is composed at each pixel's
// centre, chroma at the centre of each 2 × 2 block. One invocation of `clear` and `layer` works one
// 2 × 2 block: its four luma samples and its chroma sample, so no two invocations share a value.
// Each sample is blended on its own: chroma takes the coverage and the image alpha at the block's
// centre, not an average of the four luma samples' (D3: "sample by sample"). Rounding is from
// `f32`, as on the CPU, so a value within about 1e-5 of an exact .5 tie may round either way.

struct Frame {
    // Output width and height, both even.
    size: vec2<u32>,
    // 32-bit words of the packed NV12 output, and invocations per row of the `pack` dispatch.
    words: u32,
    row: u32,
    // Y, Cb, Cr of the background; w unused.
    background: vec4<f32>,
}

struct Layer {
    // Source point = (m.x, m.y; m.z, m.w) · output point + b.xy.
    m: vec4<f32>,
    // b.z: output pixels per source pixel; b.w: opacity.
    b: vec4<f32>,
    // The part of the source shown: left, top, right, bottom, in source pixels.
    crop: vec4<f32>,
    // The output pixels the layer may touch: left, top, right, bottom (right and bottom left out).
    bounds: vec4<u32>,
    // x: 0 for NV12 (plane0 luma, plane1 chroma), 1 for RGBA (plane0); y, z: the first block.
    kind: vec4<u32>,
}

@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var<storage, read_write> luma: array<f32>;
@group(0) @binding(2) var<storage, read_write> chroma: array<vec2<f32>>;
@group(0) @binding(3) var<storage, read_write> packed: array<u32>;

@group(1) @binding(0) var<uniform> layer: Layer;
@group(1) @binding(1) var plane0: texture_2d<u32>;
@group(1) @binding(2) var plane1: texture_2d<u32>;

@compute @workgroup_size(8, 8)
fn clear(@builtin(global_invocation_id) id: vec3<u32>) {
    let blocks = frame.size / 2u;
    if (id.x >= blocks.x || id.y >= blocks.y) {
        return;
    }
    for (var dy = 0u; dy < 2u; dy++) {
        for (var dx = 0u; dx < 2u; dx++) {
            luma[(2u * id.y + dy) * frame.size.x + 2u * id.x + dx] = frame.background.x;
        }
    }
    chroma[id.y * blocks.x + id.x] = frame.background.yz;
}

fn source(p: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(
        layer.m.x * p.x + layer.m.y * p.y + layer.b.x,
        layer.m.z * p.x + layer.m.w * p.y + layer.b.y,
    );
}

fn ramp(d: f32, scale: f32) -> f32 {
    return clamp(d * scale + 0.5, 0.0, 1.0);
}

// How much of the layer covers the sample at source point `s`, for a plane with `per` samples per
// output pixel across.
fn coverage(s: vec2<f32>, per: f32) -> f32 {
    let scale = layer.b.z * per;
    return ramp(min(s.x - layer.crop.x, layer.crop.z - s.x), scale)
        * ramp(min(s.y - layer.crop.y, layer.crop.w - s.y), scale);
}

// The four texels around `p` (in texels, centres on whole numbers), clamped to the edge, and the
// weights between them.
struct Taps {
    lo: vec2<i32>,
    hi: vec2<i32>,
    t: vec2<f32>,
}

fn taps(size: vec2<u32>, p: vec2<f32>) -> Taps {
    let c = clamp(p, vec2<f32>(0.0), vec2<f32>(size - 1u));
    let lo = vec2<u32>(c);
    let hi = min(lo + 1u, size - 1u);
    return Taps(vec2<i32>(lo), vec2<i32>(hi), c - vec2<f32>(lo));
}

fn mix4(a: vec4<f32>, b: vec4<f32>, c: vec4<f32>, d: vec4<f32>, t: vec2<f32>) -> vec4<f32> {
    let top = a + (b - a) * t.x;
    let bottom = c + (d - c) * t.x;
    return top + (bottom - top) * t.y;
}

fn load0(at: vec2<i32>) -> vec4<f32> {
    return vec4<f32>(textureLoad(plane0, at, 0));
}

fn load1(at: vec2<i32>) -> vec4<f32> {
    return vec4<f32>(textureLoad(plane1, at, 0));
}

// An RGBA texel premultiplied by its alpha: r, g, b and a from 0 to 1.
fn premultiplied(t: vec4<f32>) -> vec4<f32> {
    let a = t.w / 255.0;
    let k = a / 255.0;
    return vec4<f32>(t.x * k, t.y * k, t.z * k, a);
}

fn bilinear0(p: vec2<f32>) -> vec4<f32> {
    let q = taps(textureDimensions(plane0), p);
    return mix4(
        load0(q.lo),
        load0(vec2<i32>(q.hi.x, q.lo.y)),
        load0(vec2<i32>(q.lo.x, q.hi.y)),
        load0(q.hi),
        q.t,
    );
}

fn bilinear1(p: vec2<f32>) -> vec4<f32> {
    let q = taps(textureDimensions(plane1), p);
    return mix4(
        load1(q.lo),
        load1(vec2<i32>(q.hi.x, q.lo.y)),
        load1(vec2<i32>(q.lo.x, q.hi.y)),
        load1(q.hi),
        q.t,
    );
}

fn bilinear_premultiplied(p: vec2<f32>) -> vec4<f32> {
    let q = taps(textureDimensions(plane0), p);
    return mix4(
        premultiplied(load0(q.lo)),
        premultiplied(load0(vec2<i32>(q.hi.x, q.lo.y))),
        premultiplied(load0(vec2<i32>(q.lo.x, q.hi.y))),
        premultiplied(load0(q.hi)),
        q.t,
    );
}

// Premultiplied BT.709 limited-range Y'CbCr of premultiplied full-range R'G'B' with alpha.
fn ycbcr(c: vec4<f32>) -> vec3<f32> {
    let y = 0.2126 * c.x + 0.7152 * c.y + 0.0722 * c.z;
    return vec3<f32>(
        16.0 * c.w + 219.0 * y,
        128.0 * c.w + 224.0 * (c.z - y) / 1.8556,
        128.0 * c.w + 224.0 * (c.x - y) / 1.5748,
    );
}

// Premultiplied "over": `value` (premultiplied by `alpha`) at `f` on `out`.
fn over(out: f32, value: f32, f: f32, alpha: f32) -> f32 {
    if (f == 1.0 && alpha == 1.0) {
        return value;
    }
    return f * value + (1.0 - f * alpha) * out;
}

@compute @workgroup_size(8, 8)
fn compose_layer(@builtin(global_invocation_id) id: vec3<u32>) {
    let block = layer.kind.yz + id.xy;
    let bounds = layer.bounds;
    if (block.x >= (bounds.z + 1u) / 2u || block.y >= (bounds.w + 1u) / 2u) {
        return;
    }
    let opacity = layer.b.w;
    let image = layer.kind.x == 1u;

    // Luma, at each pixel's centre.
    for (var dy = 0u; dy < 2u; dy++) {
        for (var dx = 0u; dx < 2u; dx++) {
            let p = 2u * block + vec2<u32>(dx, dy);
            if (p.x < bounds.x || p.x >= bounds.z || p.y < bounds.y || p.y >= bounds.w) {
                continue;
            }
            let s = source(vec2<f32>(p) + 0.5);
            let f = coverage(s, 1.0) * opacity;
            if (f <= 0.0) {
                continue;
            }
            var value: f32;
            var alpha = 1.0;
            if (image) {
                let c = bilinear_premultiplied(s - 0.5);
                value = ycbcr(c).x;
                alpha = c.w;
            } else {
                value = bilinear0(s - 0.5).x;
            }
            let at = p.y * frame.size.x + p.x;
            luma[at] = over(luma[at], value, f, alpha);
        }
    }

    // Chroma, at the centre of the 2 × 2 block. The source's half-size chroma plane is sampled at
    // half the source point, so its samples are taken as sited at the centre of their 2 × 2 block,
    // on purpose and for every source (H.264 and HEVC are usually left-sited): it is what
    // `compose.rs` does, and both paths must place chroma the same way (D3, "Chroma siting").
    let half = frame.size / 2u;
    if (block.x >= half.x || block.y >= half.y) {
        return;
    }
    let s = source(vec2<f32>(2u * block + 1u));
    let f = coverage(s, 0.5) * opacity;
    if (f <= 0.0) {
        return;
    }
    var value: vec2<f32>;
    var alpha = 1.0;
    if (image) {
        let c = bilinear_premultiplied(s - 0.5);
        value = ycbcr(c).yz;
        alpha = c.w;
    } else {
        value = bilinear1(s / 2.0 - 0.5).xy;
    }
    let at = block.y * half.x + block.x;
    let out = chroma[at];
    chroma[at] = vec2<f32>(over(out.x, value.x, f, alpha), over(out.y, value.y, f, alpha));
}

// A cross-fade (#28): the two clips of a transition each change the planes below them, and
// both changes are added, as on the CPU. `keep_below` saves the planes before the outgoing
// layer; after it `swap_change` puts them back and keeps its change instead; after the incoming
// layer `add_change` adds that change. Each works one 2 × 2 block of the whole frame, as `clear`.
@group(2) @binding(0) var<storage, read_write> luma_kept: array<f32>;
@group(2) @binding(1) var<storage, read_write> chroma_kept: array<vec2<f32>>;

fn block_of(id: vec3<u32>) -> bool {
    let blocks = frame.size / 2u;
    return id.x < blocks.x && id.y < blocks.y;
}

@compute @workgroup_size(8, 8)
fn keep_below(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!block_of(id)) {
        return;
    }
    for (var dy = 0u; dy < 2u; dy++) {
        for (var dx = 0u; dx < 2u; dx++) {
            let at = (2u * id.y + dy) * frame.size.x + 2u * id.x + dx;
            luma_kept[at] = luma[at];
        }
    }
    let at = id.y * (frame.size.x / 2u) + id.x;
    chroma_kept[at] = chroma[at];
}

@compute @workgroup_size(8, 8)
fn swap_change(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!block_of(id)) {
        return;
    }
    for (var dy = 0u; dy < 2u; dy++) {
        for (var dx = 0u; dx < 2u; dx++) {
            let at = (2u * id.y + dy) * frame.size.x + 2u * id.x + dx;
            let below = luma_kept[at];
            luma_kept[at] = luma[at] - below;
            luma[at] = below;
        }
    }
    let at = id.y * (frame.size.x / 2u) + id.x;
    let below = chroma_kept[at];
    chroma_kept[at] = chroma[at] - below;
    chroma[at] = below;
}

@compute @workgroup_size(8, 8)
fn add_change(@builtin(global_invocation_id) id: vec3<u32>) {
    if (!block_of(id)) {
        return;
    }
    for (var dy = 0u; dy < 2u; dy++) {
        for (var dx = 0u; dx < 2u; dx++) {
            let at = (2u * id.y + dy) * frame.size.x + 2u * id.x + dx;
            luma[at] = luma[at] + luma_kept[at];
        }
    }
    let at = id.y * (frame.size.x / 2u) + id.x;
    chroma[at] = chroma[at] + chroma_kept[at];
}

// A code value rounded to the nearest and clamped to 0 to 255, as the CPU's saturating cast does.
fn byte(v: f32) -> u32 {
    return u32(clamp(floor(v + 0.5), 0.0, 255.0));
}

// Byte `i` of the NV12 frame: the luma plane, then Cb and Cr interleaved.
fn sample_at(i: u32) -> f32 {
    let n = frame.size.x * frame.size.y;
    if (i < n) {
        return luma[i];
    }
    let j = i - n;
    let c = chroma[j / 2u];
    return select(c.x, c.y, (j & 1u) == 1u);
}

@compute @workgroup_size(64)
fn pack(@builtin(global_invocation_id) id: vec3<u32>) {
    let word = id.y * frame.row + id.x;
    if (word >= frame.words) {
        return;
    }
    let total = frame.size.x * frame.size.y / 2u * 3u;
    var out = 0u;
    for (var k = 0u; k < 4u; k++) {
        let i = 4u * word + k;
        if (i < total) {
            out |= byte(sample_at(i)) << (8u * k);
        }
    }
    packed[word] = out;
}
