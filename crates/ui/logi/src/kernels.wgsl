// logi's kernels. Pixels are premultiplied ARGB words (`0xAARRGGBB`); every pass works on the four bytes alike, as
// glitnir's CPU kernels do, with the same integer arithmetic, so the two units give the same pixels.

struct Params {
    // the input's size
    w_in: u32,
    h_in: u32,
    // the output's size
    w_out: u32,
    h_out: u32,
    // a box pass: where output 0 reads (input index `j + off`, clamped), its radius and 2^16 / (2r + 1) rounded up
    off: i32,
    r: u32,
    inv: u32,
    // the sample pass: the region's origin less the area's (device px); the quads: the target's origin
    ox: i32,
    oy: i32,
    // the quads: how many
    count: u32,
    pad0: u32,
    pad1: u32,
}

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> src: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst: array<u32>;

fn bytes(v: u32) -> vec4<u32> {
    return vec4<u32>(v & 0xffu, (v >> 8u) & 0xffu, (v >> 16u) & 0xffu, v >> 24u);
}

fn word(c: vec4<u32>) -> u32 {
    let b = c & vec4<u32>(0xffu);
    return b.x | (b.y << 8u) | (b.z << 16u) | (b.w << 24u);
}

fn at(x: i32, y: i32) -> u32 {
    let cx = u32(clamp(x, 0, i32(p.w_in) - 1));
    let cy = u32(clamp(y, 0, i32(p.h_in) - 1));
    return src[cy * p.w_in + cx];
}

// The 4x4 averages of the area's pixels; past the right and bottom edge the edge pixels repeat.
@compute @workgroup_size(8, 8)
fn down(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.w_out || id.y >= p.h_out) {
        return;
    }
    var s = vec4<u32>(8u);
    for (var j = 0; j < 4; j++) {
        for (var i = 0; i < 4; i++) {
            s += bytes(at(i32(id.x) * 4 + i, i32(id.y) * 4 + j));
        }
    }
    dst[id.y * p.w_out + id.x] = word(s >> vec4<u32>(4u));
}

fn mean(s: vec4<u32>) -> u32 {
    return word((s * p.inv) >> vec4<u32>(16u));
}

// One box pass across: output j is the mean of inputs j + off ..= j + off + 2r.
@compute @workgroup_size(8, 8)
fn box_x(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.w_out || id.y >= p.h_out) {
        return;
    }
    let x = i32(id.x) + p.off;
    let y = i32(id.y);
    var v: u32;
    if (p.r == 0u) {
        v = at(x, y);
    } else {
        var s = vec4<u32>(p.r);
        for (var k = 0; k <= 2 * i32(p.r); k++) {
            s += bytes(at(x + k, y));
        }
        v = mean(s);
    }
    dst[id.y * p.w_out + id.x] = v;
}

// The same down.
@compute @workgroup_size(8, 8)
fn box_y(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.w_out || id.y >= p.h_out) {
        return;
    }
    let x = i32(id.x);
    let y = i32(id.y) + p.off;
    var v: u32;
    if (p.r == 0u) {
        v = at(x, y);
    } else {
        var s = vec4<u32>(p.r);
        for (var k = 0; k <= 2 * i32(p.r); k++) {
            s += bytes(at(x, y + k));
        }
        v = mean(s);
    }
    dst[id.y * p.w_out + id.x] = v;
}

// The cell a pixel lies past, and how far, in eighths: a pixel `q` from the area's edge lies 2q - 3 eighths of a cell
// past the centre of cell 0.
fn cell(q: i32) -> vec2<i32> {
    let t = 2 * q - 3;
    return vec2<i32>(t >> 3u, t & 7);
}

// The region, bilinear between the image's cell centres.
@compute @workgroup_size(8, 8)
fn sample(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.w_out || id.y >= p.h_out) {
        return;
    }
    let cy = cell(i32(id.y) + p.oy);
    let cx = cell(i32(id.x) + p.ox);
    let fy = u32(cy.y);
    let fx = u32(cx.y);
    let t0 = bytes(at(cx.x, cy.x));
    let t1 = bytes(at(cx.x + 1, cy.x));
    let b0 = bytes(at(cx.x, cy.x + 1));
    let b1 = bytes(at(cx.x + 1, cy.x + 1));
    let l = t0 * (8u - fy) + b0 * fy;
    let r = t1 * (8u - fy) + b1 * fy;
    dst[id.y * p.w_out + id.x] = word((l * (8u - fx) + r * fx + vec4<u32>(32u)) >> vec4<u32>(6u));
}

// A quad: its rectangle (x, y, w, h, device px), radius (f32 bits) and premultiplied fill.
struct Quad {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: f32,
    fill: u32,
    pad0: u32,
    pad1: u32,
}

@group(0) @binding(3) var<storage, read> quads: array<Quad>;

// The signed distance (negative inside) from (px, py) to the rounded rectangle, as glitnir's `rrect_dist`.
fn rrect_dist(q: Quad, px: f32, py: f32) -> f32 {
    let cx = f32(q.x) + f32(q.w) / 2.0;
    let cy = f32(q.y) + f32(q.h) / 2.0;
    let hw = f32(q.w) / 2.0;
    let hh = f32(q.h) / 2.0;
    let rad = clamp(q.radius, 0.0, max(min(hw, hh), 0.0));
    let qx = abs(px - cx) - (hw - rad);
    let qy = abs(py - cy) - (hh - rad);
    return sqrt(max(qx, 0.0) * max(qx, 0.0) + max(qy, 0.0) * max(qy, 0.0)) + min(max(qx, qy), 0.0) - rad;
}

// Source-over of premultiplied SRC scaled by COV (0..=255), as glitnir's `over`.
fn over(d: u32, s: u32, cov: u32) -> u32 {
    if (cov == 0u) {
        return d;
    }
    let sc = bytes(s) * cov / vec4<u32>(255u);
    let inv = 255u - sc.w;
    return word(min(sc + bytes(d) * inv / vec4<u32>(255u), vec4<u32>(255u)));
}

// The quads over the target (`dst`, `w_out` x `h_out`), in order.
@compute @workgroup_size(8, 8)
fn quad(@builtin(global_invocation_id) id: vec3<u32>) {
    if (id.x >= p.w_out || id.y >= p.h_out) {
        return;
    }
    let px = f32(i32(id.x) + p.ox) + 0.5;
    let py = f32(i32(id.y) + p.oy) + 0.5;
    let i = id.y * p.w_out + id.x;
    var d = dst[i];
    for (var n = 0u; n < p.count; n++) {
        let q = quads[n];
        let cov = clamp(0.5 - rrect_dist(q, px, py), 0.0, 1.0);
        d = over(d, q.fill, u32(cov * 255.0 + 0.5));
    }
    dst[i] = d;
}
