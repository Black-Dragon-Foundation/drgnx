//! The wire shape and the protocol number go together (audit A10, 2026-12-18: `Facts.share` became a required field with
//! no new number, so an older runner failed at `probe-result` and not at `hello`). One sample of every frame (the codec
//! tests' [`super::tests::every_frame`], each Option filled) is written as the wire writes it, and its JSON is reduced to
//! its tree of field names and value types. The hash of that tree, per frame, is kept per [`PROTO_VERSION`] in the
//! table below: a change in a frame or in any type it carries (a forseti type too) changes a hash, and the test fails
//! with the frame's name until the number is raised and the table has a row for it. Comments and code that moves
//! change nothing.
//!
//! test-pattern: pure (D); no clock, no files.

use super::PROTO_VERSION;
use serde_json::Value;

/// The shape hash of every frame of each protocol number that was released: `(tag, hash)` rows, FNV-1a over the reduced
/// tree. A new number gets a new row; the row of an old number is never changed.
const SHAPES: &[(u32, &[(&str, u64)])] = &[
    (
        9,
        &[
            ("hello", 0x9bb7ee1eb9bc2160),
            ("named", 0x6f10fc9f9eb77567),
            ("logged", 0xa7d0a3491e2d4479),
            ("hello-ok", 0x776479af1918a630),
            ("probe", 0x0f7761de7459e746),
            ("probe-result", 0x0ceee4998c2ef3db),
            ("net-changed", 0xd78ac56270d23968),
            ("ready", 0xa918ca972bdb2dea),
            ("froze", 0x32a5cad6511d0cb1),
            ("froze#1", 0xbdbaf46458cb0963),
            ("freeze", 0x5cd38b2359a36e67),
            ("thaw", 0x0882b3256f7ac597),
            ("offer", 0xbe0af539e80d4c95),
            ("admit", 0x3d709a2e27f5baed),
            ("refuse", 0x715686ed618377f8),
            ("refuse#1", 0x713ad1ec96690f3b),
            ("sync-have", 0x5636be6823f061bd),
            ("sync-need", 0xa45801b00803210c),
            ("blob", 0x4298903e7541708d),
            ("bundle", 0x6aa7f18f9ca89469),
            ("origin-fetch", 0xc19780bb8b8b31d3),
            ("start", 0x59bbaa2d4d7da8b0),
            ("units-ask", 0x18e8fab9868ba6c6),
            ("units", 0x3a387f5a8c9ad2bf),
            ("units#1", 0x0ad33ffab731c8fb),
            ("units-plan", 0x4b2373d8a7fe1d7b),
            ("units-plan#1", 0xf2360312efe4ec71),
            ("started", 0xf84ffe8ecd3f11b5),
            ("log", 0xe256b21043569f61),
            ("returned", 0xcf17159c09abbcc0),
            ("row", 0x161c3e3656a5e061),
            ("key", 0xcc4998e2f43cbc21),
            ("key-use", 0xe43a939135debe8a),
            ("finished", 0x8fc928d084546905),
            ("cancel", 0x0882b3256f7ac597),
            ("fetch", 0x7ad1c2f56282ffc9),
            ("attach", 0x3149a05105288dcd),
            ("done", 0x0882b3256f7ac597),
            ("preempting", 0xef01628eafc8e52f),
            ("draining", 0x0f7761de7459e746),
            ("idle", 0x4b2d306b6942303e),
            ("disk", 0xdd3656f8a05295e6),
            ("pins", 0x947e14345af531ac),
            ("evict", 0xcc3519805cc8fd58),
            ("evicted", 0xb307c9faf40b8ec0),
            ("disk-policy", 0xf27d13166fbb655d),
            ("reclaim", 0x4266b9b754ecd3e1),
            ("reclaimed", 0xef4398aee415c0f0),
            ("inventory", 0xf9e946a73c2e47a8),
            ("committed", 0x35cf7e847cdb0a9e),
            ("evicting", 0x2a45c6b26fe573cb),
            ("export", 0x3435460f991e1318),
            ("export-chunk", 0x1d759d102b3b277e),
            ("export-chunk#1", 0xed5d3dd251b6079a),
            ("import-begin", 0x8fc0b0d3e0de58b0),
            ("import-part", 0x36921bdacdfd99d2),
            ("import-chunk", 0xc1a8c558e26e8928),
            ("imported", 0xe033830c2101106c),
            ("copy-cancel", 0xb69bb75a50ef411a),
            ("copy-busy", 0x1ee3f32f5895e79c),
            ("item-free", 0x36e0f8dda7dbf518),
            ("telemetry-watch", 0x5719b6fb6c969f21),
            ("telemetry-unwatch", 0x6a9bc9a304616427),
            ("telemetry", 0xebb0e3162fdb017d),
            ("telemetry-range", 0x658677565d0bc795),
            ("telemetry-ranged", 0x3b675dfcedefe3dc),
            ("rules", 0xa7e0fa1051d2098f),
            ("rules#1", 0xd11ebcb6207153cf),
            ("room", 0xa03407c15589af8b),
            ("ping", 0x9c1c8a6b717a81cb),
            ("pong", 0x2851865428edc58c),
            ("pong#1", 0xf17068af7651e84e),
            ("bye", 0x671e2a618b9941b7),
        ],
    ),
    (
        10,
        &[
            ("hello", 0x9bb7ee1eb9bc2160),
            ("named", 0x6f10fc9f9eb77567),
            ("logged", 0xa7d0a3491e2d4479),
            ("hello-ok", 0x776479af1918a630),
            ("probe", 0x0f7761de7459e746),
            ("probe-result", 0x0ceee4998c2ef3db),
            ("net-changed", 0xd78ac56270d23968),
            ("ready", 0xa918ca972bdb2dea),
            ("froze", 0x32a5cad6511d0cb1),
            ("froze#1", 0xbdbaf46458cb0963),
            ("freeze", 0x5cd38b2359a36e67),
            ("thaw", 0x0882b3256f7ac597),
            ("offer", 0xbe0af539e80d4c95),
            ("admit", 0x3d709a2e27f5baed),
            ("refuse", 0x715686ed618377f8),
            ("refuse#1", 0x713ad1ec96690f3b),
            ("sync-have", 0x5636be6823f061bd),
            ("sync-need", 0xa45801b00803210c),
            ("blob", 0x4298903e7541708d),
            ("bundle", 0x6aa7f18f9ca89469),
            ("origin-fetch", 0xc19780bb8b8b31d3),
            ("start", 0x59bbaa2d4d7da8b0),
            ("units-ask", 0x18e8fab9868ba6c6),
            ("units", 0x3a387f5a8c9ad2bf),
            ("units#1", 0x0ad33ffab731c8fb),
            ("units-plan", 0x4b2373d8a7fe1d7b),
            ("units-plan#1", 0xf2360312efe4ec71),
            ("started", 0xf84ffe8ecd3f11b5),
            ("log", 0xe256b21043569f61),
            ("returned", 0xcf17159c09abbcc0),
            ("row", 0x161c3e3656a5e061),
            ("key", 0xcc4998e2f43cbc21),
            ("key-use", 0xe43a939135debe8a),
            ("finished", 0x8fc928d084546905),
            ("cancel", 0x0882b3256f7ac597),
            ("fetch", 0x7ad1c2f56282ffc9),
            ("attach", 0x3149a05105288dcd),
            ("done", 0x0882b3256f7ac597),
            ("preempting", 0xef01628eafc8e52f),
            ("draining", 0x0f7761de7459e746),
            ("idle", 0x4b2d306b6942303e),
            ("disk", 0xdd3656f8a05295e6),
            ("pins", 0x947e14345af531ac),
            ("evict", 0xcc3519805cc8fd58),
            ("evicted", 0xb307c9faf40b8ec0),
            ("disk-policy", 0xe471eb554bfbc9f4),
            ("reclaim", 0x4266b9b754ecd3e1),
            ("reclaimed", 0xef4398aee415c0f0),
            ("inventory", 0xf9e946a73c2e47a8),
            ("committed", 0x35cf7e847cdb0a9e),
            ("evicting", 0x2a45c6b26fe573cb),
            ("export", 0x3435460f991e1318),
            ("export-chunk", 0x1d759d102b3b277e),
            ("export-chunk#1", 0xed5d3dd251b6079a),
            ("import-begin", 0x8fc0b0d3e0de58b0),
            ("import-part", 0x36921bdacdfd99d2),
            ("import-chunk", 0xc1a8c558e26e8928),
            ("imported", 0xe033830c2101106c),
            ("copy-cancel", 0xb69bb75a50ef411a),
            ("copy-busy", 0x1ee3f32f5895e79c),
            ("item-free", 0x36e0f8dda7dbf518),
            ("telemetry-watch", 0x5719b6fb6c969f21),
            ("telemetry-unwatch", 0x6a9bc9a304616427),
            ("telemetry", 0xebb0e3162fdb017d),
            ("telemetry-range", 0x658677565d0bc795),
            ("telemetry-ranged", 0x3b675dfcedefe3dc),
            ("rules", 0xa7e0fa1051d2098f),
            ("rules#1", 0xd11ebcb6207153cf),
            ("room", 0xa03407c15589af8b),
            ("ping", 0x9c1c8a6b717a81cb),
            ("pong", 0x2851865428edc58c),
            ("pong#1", 0xf17068af7651e84e),
            ("bye", 0x671e2a618b9941b7),
        ],
    ),
    (
        11,
        &[
            ("hello", 0x9bb7ee1eb9bc2160),
            ("named", 0x6f10fc9f9eb77567),
            ("logged", 0xa7d0a3491e2d4479),
            ("hello-ok", 0x776479af1918a630),
            ("probe", 0x0f7761de7459e746),
            ("probe-result", 0x0ceee4998c2ef3db),
            ("net-changed", 0xd78ac56270d23968),
            ("ready", 0xa918ca972bdb2dea),
            ("froze", 0x32a5cad6511d0cb1),
            ("froze#1", 0xbdbaf46458cb0963),
            ("freeze", 0x5cd38b2359a36e67),
            ("thaw", 0x0882b3256f7ac597),
            ("offer", 0xbe0af539e80d4c95),
            ("admit", 0x3d709a2e27f5baed),
            ("refuse", 0x715686ed618377f8),
            ("refuse#1", 0x713ad1ec96690f3b),
            ("sync-have", 0x5636be6823f061bd),
            ("sync-need", 0xa45801b00803210c),
            ("blob", 0x4298903e7541708d),
            ("bundle", 0x6aa7f18f9ca89469),
            ("origin-fetch", 0xc19780bb8b8b31d3),
            ("start", 0x59bbaa2d4d7da8b0),
            ("units-ask", 0x18e8fab9868ba6c6),
            ("units", 0x3a387f5a8c9ad2bf),
            ("units#1", 0x0ad33ffab731c8fb),
            ("units-plan", 0x4b2373d8a7fe1d7b),
            ("units-plan#1", 0xf2360312efe4ec71),
            ("started", 0xf84ffe8ecd3f11b5),
            ("log", 0xe256b21043569f61),
            ("returned", 0xcf17159c09abbcc0),
            ("row", 0x161c3e3656a5e061),
            ("key", 0xcc4998e2f43cbc21),
            ("key-use", 0xe43a939135debe8a),
            ("finished", 0x8fc928d084546905),
            ("cancel", 0x0882b3256f7ac597),
            ("fetch", 0x7ad1c2f56282ffc9),
            ("attach", 0x3149a05105288dcd),
            ("done", 0x0882b3256f7ac597),
            ("preempting", 0xef01628eafc8e52f),
            ("draining", 0x0f7761de7459e746),
            ("idle", 0x4b2d306b6942303e),
            ("disk", 0x5232199bf32359f4),
            ("pins", 0xbc810361ea512ae6),
            ("evict", 0xcc3519805cc8fd58),
            ("evicted", 0xb307c9faf40b8ec0),
            ("disk-policy", 0xe471eb554bfbc9f4),
            ("reclaim", 0x4266b9b754ecd3e1),
            ("reclaimed", 0xef4398aee415c0f0),
            ("inventory", 0xf9e946a73c2e47a8),
            ("committed", 0x35cf7e847cdb0a9e),
            ("evicting", 0x2a45c6b26fe573cb),
            ("export", 0x3435460f991e1318),
            ("export-chunk", 0x1d759d102b3b277e),
            ("export-chunk#1", 0xed5d3dd251b6079a),
            ("import-begin", 0x8fc0b0d3e0de58b0),
            ("import-part", 0x36921bdacdfd99d2),
            ("import-chunk", 0xc1a8c558e26e8928),
            ("imported", 0xe033830c2101106c),
            ("copy-cancel", 0xb69bb75a50ef411a),
            ("copy-busy", 0x1ee3f32f5895e79c),
            ("item-free", 0x36e0f8dda7dbf518),
            ("telemetry-watch", 0x5719b6fb6c969f21),
            ("telemetry-unwatch", 0x6a9bc9a304616427),
            ("telemetry", 0xebb0e3162fdb017d),
            ("telemetry-range", 0x658677565d0bc795),
            ("telemetry-ranged", 0x3b675dfcedefe3dc),
            ("rules", 0xa7e0fa1051d2098f),
            ("rules#1", 0xd11ebcb6207153cf),
            ("room", 0xa03407c15589af8b),
            ("ping", 0x9c1c8a6b717a81cb),
            ("pong", 0x2851865428edc58c),
            ("pong#1", 0xf17068af7651e84e),
            ("bye", 0x671e2a618b9941b7),
        ],
    ),
    (
        12,
        &[
            ("hello", 0x9bb7ee1eb9bc2160),
            ("named", 0x6f10fc9f9eb77567),
            ("logged", 0xa7d0a3491e2d4479),
            ("hello-ok", 0xb27050a4223843aa),
            ("probe", 0x0f7761de7459e746),
            ("probe-result", 0x0ceee4998c2ef3db),
            ("net-changed", 0xd78ac56270d23968),
            ("state", 0xf13b0e29be99c8e3),
            ("froze", 0x88fd05f15406632a),
            ("froze#1", 0x07ab7ba67948bfd1),
            ("thawed", 0xa94cec2cbf1b33f8),
            ("freeze", 0x5cd38b2359a36e67),
            ("thaw", 0x0882b3256f7ac597),
            ("pull", 0x9004886c741f8449),
            ("job", 0x9d78b26cd3a4d5c4),
            ("no-job", 0xbe2aeb6b32fd779d),
            ("job-waiting", 0xa9afcfa48d1af1a1),
            ("admit", 0x3d709a2e27f5baed),
            ("refuse", 0x715686ed618377f8),
            ("refuse#1", 0x713ad1ec96690f3b),
            ("sync-have", 0x5636be6823f061bd),
            ("sync-need", 0xa45801b00803210c),
            ("blob", 0x4298903e7541708d),
            ("bundle", 0x6aa7f18f9ca89469),
            ("origin-fetch", 0xc19780bb8b8b31d3),
            ("start", 0x59bbaa2d4d7da8b0),
            ("units-ask", 0x18e8fab9868ba6c6),
            ("units", 0x3a387f5a8c9ad2bf),
            ("units#1", 0x0ad33ffab731c8fb),
            ("units-plan", 0x4b2373d8a7fe1d7b),
            ("units-plan#1", 0xf2360312efe4ec71),
            ("started", 0xf84ffe8ecd3f11b5),
            ("log", 0xe256b21043569f61),
            ("returned", 0xcf17159c09abbcc0),
            ("row", 0x161c3e3656a5e061),
            ("key", 0xcc4998e2f43cbc21),
            ("key-use", 0xe43a939135debe8a),
            ("finished", 0x8fc928d084546905),
            ("cancel", 0x0882b3256f7ac597),
            ("fetch", 0x7ad1c2f56282ffc9),
            ("attach", 0x3149a05105288dcd),
            ("done", 0x0882b3256f7ac597),
            ("preempting", 0xef01628eafc8e52f),
            ("draining", 0x0f7761de7459e746),
            ("idle", 0x4b2d306b6942303e),
            ("disk", 0x9c4f9679bdc55dc1),
            ("pins", 0xbc810361ea512ae6),
            ("evict", 0xcc3519805cc8fd58),
            ("evicted", 0xb307c9faf40b8ec0),
            ("disk-policy", 0xe471eb554bfbc9f4),
            ("reclaim", 0x4266b9b754ecd3e1),
            ("reclaimed", 0xef4398aee415c0f0),
            ("inventory", 0xf9e946a73c2e47a8),
            ("committed", 0x35cf7e847cdb0a9e),
            ("evicting", 0x2a45c6b26fe573cb),
            ("export", 0x3435460f991e1318),
            ("export-chunk", 0x1d759d102b3b277e),
            ("export-chunk#1", 0xed5d3dd251b6079a),
            ("import-begin", 0x8fc0b0d3e0de58b0),
            ("import-part", 0x36921bdacdfd99d2),
            ("import-chunk", 0xc1a8c558e26e8928),
            ("imported", 0xe033830c2101106c),
            ("copy-cancel", 0xb69bb75a50ef411a),
            ("copy-busy", 0x1ee3f32f5895e79c),
            ("item-free", 0x36e0f8dda7dbf518),
            ("telemetry-watch", 0x5719b6fb6c969f21),
            ("telemetry-unwatch", 0x6a9bc9a304616427),
            ("telemetry", 0xebb0e3162fdb017d),
            ("telemetry-range", 0x658677565d0bc795),
            ("telemetry-ranged", 0x3b675dfcedefe3dc),
            ("rules", 0xa7e0fa1051d2098f),
            ("rules#1", 0xd11ebcb6207153cf),
            ("machine", 0x73b41a7d74609fe3),
            ("ceiling", 0x6de52bbd63bd393c),
            ("ping", 0x9c1c8a6b717a81cb),
            ("pong", 0x2851865428edc58c),
            ("pong#1", 0xf17068af7651e84e),
            ("bye", 0x671e2a618b9941b7),
        ],
    ),
    (
        13,
        &[
            ("hello", 0x9bb7ee1eb9bc2160),
            ("named", 0x6f10fc9f9eb77567),
            ("logged", 0xa7d0a3491e2d4479),
            ("hello-ok", 0xb27050a4223843aa),
            ("probe", 0x0f7761de7459e746),
            ("probe-result", 0x0ceee4998c2ef3db),
            ("net-changed", 0xd78ac56270d23968),
            ("state", 0xf13b0e29be99c8e3),
            ("froze", 0x88fd05f15406632a),
            ("froze#1", 0x07ab7ba67948bfd1),
            ("thawed", 0xa94cec2cbf1b33f8),
            ("freeze", 0x5cd38b2359a36e67),
            ("thaw", 0x0882b3256f7ac597),
            ("pull", 0x9004886c741f8449),
            ("job", 0x058b8c1d8180a17b),
            ("no-job", 0xbe2aeb6b32fd779d),
            ("job-waiting", 0xa9afcfa48d1af1a1),
            ("admit", 0x3d709a2e27f5baed),
            ("refuse", 0x715686ed618377f8),
            ("refuse#1", 0x713ad1ec96690f3b),
            ("sync-have", 0x5636be6823f061bd),
            ("sync-need", 0xa45801b00803210c),
            ("blob", 0x4298903e7541708d),
            ("bundle", 0x6aa7f18f9ca89469),
            ("origin-fetch", 0xc19780bb8b8b31d3),
            ("start", 0x59bbaa2d4d7da8b0),
            ("units-ask", 0x18e8fab9868ba6c6),
            ("units", 0x3a387f5a8c9ad2bf),
            ("units#1", 0x0ad33ffab731c8fb),
            ("units-plan", 0x4b2373d8a7fe1d7b),
            ("units-plan#1", 0xf2360312efe4ec71),
            ("started", 0xf84ffe8ecd3f11b5),
            ("log", 0xe256b21043569f61),
            ("returned", 0xcf17159c09abbcc0),
            ("row", 0x161c3e3656a5e061),
            ("key", 0xcc4998e2f43cbc21),
            ("key-use", 0xe43a939135debe8a),
            ("finished", 0x8fc928d084546905),
            ("cancel", 0x0882b3256f7ac597),
            ("fetch", 0x7ad1c2f56282ffc9),
            ("attach", 0x3149a05105288dcd),
            ("done", 0x0882b3256f7ac597),
            ("preempting", 0xef01628eafc8e52f),
            ("draining", 0x0f7761de7459e746),
            ("idle", 0x4b2d306b6942303e),
            ("disk", 0x9c4f9679bdc55dc1),
            ("pins", 0xbc810361ea512ae6),
            ("evict", 0xcc3519805cc8fd58),
            ("evicted", 0xb307c9faf40b8ec0),
            ("disk-policy", 0xe471eb554bfbc9f4),
            ("reclaim", 0x4266b9b754ecd3e1),
            ("reclaimed", 0xef4398aee415c0f0),
            ("inventory", 0xf9e946a73c2e47a8),
            ("committed", 0x35cf7e847cdb0a9e),
            ("evicting", 0x2a45c6b26fe573cb),
            ("export", 0x3435460f991e1318),
            ("export-chunk", 0x1d759d102b3b277e),
            ("export-chunk#1", 0xed5d3dd251b6079a),
            ("import-begin", 0x8fc0b0d3e0de58b0),
            ("import-part", 0x36921bdacdfd99d2),
            ("import-chunk", 0xc1a8c558e26e8928),
            ("imported", 0xe033830c2101106c),
            ("copy-cancel", 0xb69bb75a50ef411a),
            ("copy-busy", 0x1ee3f32f5895e79c),
            ("item-free", 0x36e0f8dda7dbf518),
            ("telemetry-watch", 0x5719b6fb6c969f21),
            ("telemetry-unwatch", 0x6a9bc9a304616427),
            ("telemetry", 0xebb0e3162fdb017d),
            ("telemetry-range", 0x658677565d0bc795),
            ("telemetry-ranged", 0x3b675dfcedefe3dc),
            ("rules", 0xa7e0fa1051d2098f),
            ("rules#1", 0xd11ebcb6207153cf),
            ("machine", 0x73b41a7d74609fe3),
            ("ceiling", 0x6de52bbd63bd393c),
            ("ping", 0x9c1c8a6b717a81cb),
            ("pong", 0x2851865428edc58c),
            ("pong#1", 0xf17068af7651e84e),
            ("bye", 0x671e2a618b9941b7),
        ],
    ),
    (
        14,
        &[
            ("hello", 0x9bb7ee1eb9bc2160),
            ("named", 0x6f10fc9f9eb77567),
            ("logged", 0xa7d0a3491e2d4479),
            ("hello-ok", 0x4e8b448564aac3ad),
            ("probe", 0x0f7761de7459e746),
            ("probe-result", 0xfcb65b0044a48c76),
            ("net-changed", 0xd78ac56270d23968),
            ("state", 0x586aeb83161dc76d),
            ("froze", 0xfb0239de93489ecb),
            ("froze#1", 0x07ab7ba67948bfd1),
            ("thawed", 0xa94cec2cbf1b33f8),
            ("freeze", 0x5cd38b2359a36e67),
            ("thaw", 0x0882b3256f7ac597),
            ("pull", 0x9004886c741f8449),
            ("job", 0x058b8c1d8180a17b),
            ("no-job", 0xbe2aeb6b32fd779d),
            ("job-waiting", 0xe049186cccd52757),
            ("admit", 0x3d709a2e27f5baed),
            ("refuse", 0x715686ed618377f8),
            ("refuse#1", 0x713ad1ec96690f3b),
            ("sync-have", 0x5636be6823f061bd),
            ("sync-need", 0xa45801b00803210c),
            ("blob", 0x4298903e7541708d),
            ("bundle", 0x6aa7f18f9ca89469),
            ("origin-fetch", 0xc19780bb8b8b31d3),
            ("start", 0x59bbaa2d4d7da8b0),
            ("units-ask", 0x18e8fab9868ba6c6),
            ("units", 0x3a387f5a8c9ad2bf),
            ("units#1", 0x0ad33ffab731c8fb),
            ("units-plan", 0x4b2373d8a7fe1d7b),
            ("units-plan#1", 0xf2360312efe4ec71),
            ("started", 0xf84ffe8ecd3f11b5),
            ("log", 0xe256b21043569f61),
            ("returned", 0xcf17159c09abbcc0),
            ("row", 0x161c3e3656a5e061),
            ("key", 0xcc4998e2f43cbc21),
            ("key-use", 0xe43a939135debe8a),
            ("finished", 0x8fc928d084546905),
            ("cancel", 0x0882b3256f7ac597),
            ("fetch", 0x7ad1c2f56282ffc9),
            ("attach", 0x3149a05105288dcd),
            ("done", 0x0882b3256f7ac597),
            ("preempting", 0xef01628eafc8e52f),
            ("draining", 0x0f7761de7459e746),
            ("idle", 0x4b2d306b6942303e),
            ("disk", 0x9c4f9679bdc55dc1),
            ("pins", 0xbc810361ea512ae6),
            ("evict", 0xcc3519805cc8fd58),
            ("evicted", 0xb307c9faf40b8ec0),
            ("disk-policy", 0xe471eb554bfbc9f4),
            ("reclaim", 0x4266b9b754ecd3e1),
            ("reclaimed", 0xef4398aee415c0f0),
            ("inventory", 0xf9e946a73c2e47a8),
            ("committed", 0x35cf7e847cdb0a9e),
            ("evicting", 0x2a45c6b26fe573cb),
            ("export", 0x3435460f991e1318),
            ("export-chunk", 0x1d759d102b3b277e),
            ("export-chunk#1", 0xed5d3dd251b6079a),
            ("import-begin", 0x8fc0b0d3e0de58b0),
            ("import-part", 0x36921bdacdfd99d2),
            ("import-chunk", 0xc1a8c558e26e8928),
            ("imported", 0xe033830c2101106c),
            ("copy-cancel", 0xb69bb75a50ef411a),
            ("copy-busy", 0x1ee3f32f5895e79c),
            ("item-free", 0x36e0f8dda7dbf518),
            ("telemetry-watch", 0x5719b6fb6c969f21),
            ("telemetry-unwatch", 0x6a9bc9a304616427),
            ("telemetry", 0xebb0e3162fdb017d),
            ("telemetry-range", 0x658677565d0bc795),
            ("telemetry-ranged", 0x3b675dfcedefe3dc),
            ("rules", 0xa7e0fa1051d2098f),
            ("rules#1", 0xd11ebcb6207153cf),
            ("machine", 0x941a021e617ada78),
            ("ceiling", 0x6de52bbd63bd393c),
            ("ping", 0x9c1c8a6b717a81cb),
            ("pong", 0x2851865428edc58c),
            ("pong#1", 0xf17068af7651e84e),
            ("bye", 0x671e2a618b9941b7),
        ],
    ),
];

/// FNV-1a, 64 bit: fixed by its definition, so the table reads the same on every toolchain.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The tree of V: objects as their sorted field names with the trees of their values, arrays as the merged tree of their
/// elements, scalars as their type.
fn tree(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(_) => "bool".into(),
        Value::Number(_) => "num".into(),
        Value::String(_) => "str".into(),
        Value::Array(items) => {
            let mut kinds: Vec<String> = items.iter().map(tree).collect();
            kinds.sort();
            kinds.dedup();
            format!("[{}]", kinds.join("|"))
        }
        Value::Object(map) => {
            let mut fields: Vec<(&String, String)> =
                map.iter().map(|(k, v)| (k, tree(v))).collect();
            fields.sort();
            let body: Vec<String> = fields
                .into_iter()
                .map(|(k, t)| format!("{k}:{t}"))
                .collect();
            format!("{{{}}}", body.join(","))
        }
    }
}

/// The `(tag, hash)` of every sample frame, in the order of `every_frame`; a tag the samples hold twice is told apart.
fn shapes_now() -> Vec<(String, u64)> {
    let mut seen: Vec<String> = vec![];
    super::tests::every_frame()
        .iter()
        .map(|f| {
            let mut w = super::FrameWriter::new(Vec::new());
            w.write(f).unwrap();
            let bytes = w.into_inner();
            let line = bytes.split(|b| *b == b'\n').next().unwrap();
            let json: Value = serde_json::from_slice(line).unwrap();
            let tag = json["t"].as_str().unwrap_or("?").to_string();
            let n = seen.iter().filter(|s| **s == tag).count();
            seen.push(tag.clone());
            let name = if n == 0 { tag } else { format!("{tag}#{n}") };
            (name, fnv(tree(&json).as_bytes()))
        })
        .collect()
}

fn rows(now: &[(String, u64)]) -> String {
    now.iter()
        .map(|(t, h)| format!("(\"{t}\", {h:#018x}),"))
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn frame_shape_matches_proto_version() {
    let now = shapes_now();
    let Some((_, released)) = SHAPES.iter().find(|(v, _)| *v == PROTO_VERSION) else {
        panic!(
            "PROTO_VERSION {PROTO_VERSION} has no row in SHAPES: add `({PROTO_VERSION}, &[{}])`",
            rows(&now)
        );
    };
    let changed: Vec<&str> = now
        .iter()
        .filter(|(t, h)| released.iter().find(|(rt, _)| rt == t).map(|(_, rh)| rh) != Some(h))
        .map(|(t, _)| t.as_str())
        .collect();
    let gone: Vec<&str> = released
        .iter()
        .filter(|(rt, _)| !now.iter().any(|(t, _)| t == rt))
        .map(|(rt, _)| *rt)
        .collect();
    assert!(
        changed.is_empty() && gone.is_empty(),
        "the wire's shape changed under PROTO_VERSION {PROTO_VERSION} (changed or new: {changed:?}; gone: {gone:?}): raise the \
         number and say what changed in its doc, then add `(NEW, &[{}])` to SHAPES",
        rows(&now)
    );
}

#[test]
fn the_shape_table_has_one_row_per_number_and_none_ahead_of_the_number() {
    let mut last = 0;
    for (v, _) in SHAPES {
        assert!(
            *v > last,
            "SHAPES is in ascending order, one row per number: {v}"
        );
        assert!(
            *v <= PROTO_VERSION,
            "a row for {v} is ahead of PROTO_VERSION {PROTO_VERSION}"
        );
        last = *v;
    }
}
