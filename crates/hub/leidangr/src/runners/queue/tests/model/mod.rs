//! The runner model (prevention D, `docs/develop/testing.md`, "The runner model"): one test that drives the real queue
//! owner and real `serve`s on the fake platform through a model network and one virtual clock, in an order the driver
//! decides. This batch holds the test doors it uses: a wired session (`Session::wired`), `serve` by hand with deferred
//! calls (`sleipnir::serve::Hand`), the control plane's work meter (`saman::plane::spend`) and the wall-clock jump
//! (`stund::Manual::jump_wall`).

mod doors;
