# glitnir

Glitnir (the compositor) is a small Rust library (no C entry point: it exports no symbol). It composes layers,
shadows and rounded corners into a buffer it is handed, and tracks the damage. Its API takes ids, rectangles, pixels and
parameters only, so it knows nothing of the program that embeds it.

## Crate rules

- Standard library only. A third-party crate needs a reason, and every one is locked
  (`Cargo.lock`, which carries each crate's SHA-256; builds run `--locked`), licence-checked (the workspace's
  `deny.toml`) and listed here with that reason:
  - `png =0.18.1` (feature `images`, no default features): PNG decoding in safe Rust, so untrusted PNGs never reach
    libpng. It brings `fdeflate`, `flate2` (with `miniz_oxide`), `crc32fast`, `bitflags`, `adler2`, `simd-adler32`
    and `cfg-if`; none starts a thread. `zlib-rs` is locked as an optional dependency of `flate2` but
    not built.
  - `gif =0.14.2` (feature `images`, no default features but `std`, without which it is empty): GIF's LZW rasters
    in safe Rust, instead of giflib. It brings `weezl`; no thread.
  - `image-webp =0.2.4` (feature `images`, no default features): VP8, VP8L and ALPH decoding in safe Rust, instead
    of libwebp. It brings `byteorder-lite` and `quick-error`; no thread.
  - `hlidskjalf` (path `../../core/hlidskjalf`): Hlidskjalf's line model.
- Builds are locked: `cargo build --release --locked`. Cargo fetches the locked crates from crates.io.
- The image decoders' errors are the `images::GLITNIR_E_*` codes; they catch a panic and answer `GLITNIR_E_PANIC`
  (-1). The rest of the crate answers `villa::Result` or plain values.

## Compose kernels and shadows

Pixels are premultiplied ARGB32 (Cairo's native-endian `0xAARRGGBB`), read and written in place through strided
views (`kernels::{Pixels, PixelsMut, Mask}`).

- `kernels::kernels()` returns the machine's kernels, chosen once: on x86-64 the AVX2 build where the CPU has it,
  else the baseline; on aarch64 the baseline build is already NEON. Both builds compile the same row bodies.
  `copy`, `over_const` (a layer's opacity), `over` (a translucent source), `mask_over` (source × coverage ×
  opacity) and `solid_over` (a colour through coverage) use pixman's exact x·a/255 arithmetic: OVER equals
  `pixman_image_composite32` bit for bit for premultiplied input.
- `corner_coverage(r)` is the 2r×2r coverage of the disc around the corner arcs' centre; its quadrants are a
  rectangle's four r×r corner squares in place. Pixels on the arc take 16×16 samples (within 1/255 of 16×16
  supersampling); the rest are exact. Cached per radius.
- `ring` redraws the host's square border along the rounded path, in the corner squares only, so straight edges keep
  the host's pixels. `ring_coverage(r, b)` gives the ring mask and the `inner` mask a bordered layer's corners use.
- `decor_corners` draws a decorated box's rounded corners (PD) from one premultiplied
  tile per (radius, border, colours) built from those masks (`decor_tile`, the 32 most recently used): OVER the
  pixels for a box just drawn, replacing the corner squares for the repaint of a run's end. A Cairo fill along a
  curve costs several µs per call; the tile is a copy or one OVER pass.
- `shadow::ShadowCache` holds nine-slice shadow tiles (one corner tile mirrored four ways, two 1-D edge profiles and
  the middle value) of the Gaussian-blurred rounded rectangle in closed form (Evan Wallace's method, 8 samples), keyed
  by size class, radius, blur, spread, colour and scale, the 64 most recently used. σ = blur / 2; the shadow reaches
  3σ past its box. Tiles hold one sample every 2 px from σ 8 and every 4 px from σ 16, sampled bilinearly: the
  coarsest that keeps the error within 2/255 of an 8×8-supersampled rounded rectangle convolved with an exact
  Gaussian.
- `blur::Backdrop` keeps what lies beneath a translucent layer, blurred, at ¼ resolution, for the composite to sample
  bilinearly: a 4×4 box average, then three running-sum box passes per axis (the kernels `down4`, `box_h`, `box_v`,
  `bilerp`), at a cost that does not depend on σ. The image holds the layer's region plus `blur::margin(σ)` (3σ, a
  multiple of 4). `update` recomputes only the rows the source's damage reaches, and a change of σ, scale, region or
  source size recomputes it all; it returns the part of the region whose samples changed. Past the source, and past the
  image, the edge repeats. Box radii are whole cells, so σ takes effect in steps, and below 2 device pixels it blurs only
  as far as the averaging does.

## Layers and backings

There is no scene tree and no global store. A host's frame is a list of `layer::LayerCommit`s; a content layer
carries its primitives as an immutable `Arc<committed::Committed>` (`PrimLayer`s: an id, a rectangle and the
primitives), made with `Committed::one(rect, prims)`. `paint::paint` paints a list of rectangles of `Committed`s into the
target of a window's `pool::Pool`: the pool is the one owner of the states of the shared buffers, and `slots::Slots` is the
rule of the choice, the ages and what each one owes. `backing::Backing` is a picture in plain memory for what no compositor
reads (a scene for a file, a test). `damage::Damage` is a caller-owned damage region (`add`, `scroll`, `take`; `damage::ALL`
is the whole frame). The shell (`skel`) puts the layers on compositor subsurfaces; the render plan (`plan`) chooses
how each is drawn. Each caller owns its state; nothing here takes a process-wide lock.

The `pixman-oracle` feature (Linux; `build.rs` links the system's `pixman-1`) adds the test that compares the
kernels with pixman; the runner checks run it on Linux.

## Labels

`decor::place` places a label per anchor (`decor::Anchor`: the first glyph of a labelled run, its clip and a sprite
key, in layer pixels) whose sprite the caller's `decor::Sprites` holds (64 sprites, least recently used out): above
the glyph, below it on the window's first text row, shifted right past an earlier label on the row, one row further
from the text when the shift would leave the layer. Sprites are drawn as given, at the layer's device scale, never
resampled.

## Checks

The crate takes the workspace's checks: `ratatoskr jobs check WORKTREE tag=T fmt clippy build nextest`. The licence
policy is the workspace's `deny.toml`.

## Damage

`damage::Damage` is one frame's pending damage (device pixels; at most 32 rectangles, `region.rs`), owned by its
caller: `add` adds a rectangle (`damage::ALL` the whole frame), `scroll` a scroll's area and the strip it left stale.
A rectangle the damage already contains adds nothing, and a new one drops those it contains. `take` takes the damage
(it then has none). Whole-frame damage reads back as `{0, 0, i32::MAX, i32::MAX}`, which the host clips to the frame.

The frame-time record's `backfill_rate` is -1 when no entry knows whether its paint back-filled (`backfill` 2).

## Image decoders

Feature `images` (on by default): `glitnir_img_decode (format, data, len, params, out)` decodes encoded bytes into
`width * height` words `0x00RRGGBB` and an optional mask (255 draw, 0 transparent), both from the C library's
`calloc`, so the host frees them with `free` or `glitnir_img_free` (plain Rust `unsafe fn`s with raw-pointer
contracts; nothing is exported). The call is stateless: no lock, no global state, no thread, no callback, so the host
calls it on any thread (its image worker); a panic is caught inside and returns `GLITNIR_E_PANIC`, freeing whatever
the decode had allocated.

Every allocation is bounded: the header's width and height are checked against the caller's limits and
`MAX_PIXELS` (2^27) before the result is allocated, rows are decoded one at a time (no whole raw image), and the
`png` crate's own limit (64 MiB for its buffers and chunks) stays at its default.

The crates allocate infallibly and Rust aborts the process when an allocation fails (a hook cannot catch it), so a
decode asks first: from the header's size it estimates the most heap it needs at once (`images::reserve`: bytes a
pixel times the buffers the format holds together), refuses an estimate over `MAX_DECODE_BYTES` (4 GiB), and probes
that the allocator can give it (`try_reserve_exact`, given back at once). A refusal is `GLITNIR_IMG_E_NOMEM`, as the C
decoders answered an allocation failure. An animation asks again before each frame it composes.

PNG (`images/png.rs`) gives libpng's pixels for the host's transformations: 16-bit samples keep their high byte,
palettes and low-depth gray expand (gray scaled ×255, ×85, ×17), gray becomes RGB; a `tRNS` key or a palette whose
alphas are all 0 or 255 makes a mask, any other alpha is composited over the caller's background with
`png_composite`'s rounding (`images/composite.rs`, checked against every 8-bit case) at the file's depth, before
the 16-bit strip. `tRNS` and `bKGD` are read as libpng reads them (lengths, order, CRC). libpng composites in linear
light when the file carries `gAMA`, `sRGB`, `iCCP` or `cICP`; such an image with alpha to composite returns
`GLITNIR_IMG_E_HOST`, and the host decodes it itself. Error texts are the crate's.

GIF (`images/gif.rs`) reads the file's records as giflib's `DGifSlurp` does (its error texts and quirks: an
extension's continuation sub-blocks, a code size over 8, a missing trailer, a frame outside the screen checked after
the whole file is read) with a walker of its own, and decodes each frame's raster with the `gif` crate's `Decoder`
over a one-frame file built from the frame's bytes: the crate's `FrameDecoder` loops forever on LZW data that ends
early, so it is not used. Frames are composed by a port of the host's GIF loader: the frame background outside frame
0, disposal (none, background, previous), transparency, the delay and the extension blocks (returned as
function, length, bytes triples). WebP (`images/webp.rs`) decodes a still with `image-webp` and composites it over
the background with the host's single-precision formula; an animation's container is read as `WebPDemux` reads it,
each frame's chunks are decoded as a still image of their own (`image-webp`'s own animation path composites with
the file's background hint, libwebp's does not), and the canvas is built by a port of libwebp's `anim_decode.c`
(key frames, `BlendPixelNonPremult` checked against every alpha pair, dispose to background; `images/anim.rs`).

Animations: the crate keeps no state between calls. When the caller sets `keep`, the decode returns its animation
state (`out.anim`, an opaque pointer with its size in `anim_bytes`) and the next call may hand it back in
`params.anim` (the call then owns it, also when it fails; `data` may be NULL) to decode the next frame from the
current one, as the C cores' caches do; `glitnir_img_anim_free` frees one the caller drops. An animation has at most
`MAX_FRAMES` (2^18) frames; more fail as an allocation would.

### Fuzzing the image decoders

`crates/ui/glitnir-fuzz/` is a cargo-fuzz crate (its own workspace, a sibling of this crate; nightly only). Its target `image_decode` feeds
arbitrary bytes as a PNG, GIF or WebP to `glitnir_img_decode` with random parameters, decodes animations again from
the state handed back, and fails on a panic, a mismatch between the return value and `out.err`, an oversize result or a
result left behind on error. From the repository root, with a nightly and `cargo-fuzz`:

    cargo +nightly fuzz run --fuzz-dir crates/ui/glitnir-fuzz image_decode CORPUS_DIR -- \
        -max_total_time=600 -rss_limit_mb=3072 -max_len=65536 -dict=crates/ui/glitnir-fuzz/image.dict

A crash lands in `crates/ui/glitnir-fuzz/artifacts/`; turn the input into a unit test next to the format's code.

## Limits

The image decoders catch a panic (`GLITNIR_E_PANIC`); every other call returns its error as a status code, and a
panic elsewhere unwinds into the caller (the editor's own code). Three failures nothing can catch abort the process: an allocation failure, a second panic while one is
being handled, and a stack overflow. To keep the first rare, the frame-time rings are preallocated and the caches
bounded.
