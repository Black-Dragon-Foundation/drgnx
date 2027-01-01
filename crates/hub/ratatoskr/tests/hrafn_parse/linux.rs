//! What only Linux can show of the parse worker: it loads a library through the descriptor it hashed.

use super::*;

/// What is hashed is what is loaded: the library's file is replaced between the two (as a writer of the folder could), and
/// the worker still serves the grammar it hashed, because it loads through the descriptor it hashed. Linux only: the
/// descriptor is named through /proc; macOS loads by path, inside a sandbox that grants the one file read-only
/// (`hrafn::chunk::worker::serve_with`).
#[test]
fn the_library_loaded_is_the_one_hashed_whatever_the_path_becomes() {
    saman::entry(|b| {
        use hrafn::chunk::worker::{Reply, read_frame, serve_with, write_frame};
        let (real, sha) = lib_of(b, "c-sharp");
        let (other, _) = lib_of(b, "fixture:loopy");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("libx.so");
        eitri::fs::copy(b, &real, &path).unwrap();
        let mut input = Vec::new();
        write_frame(&mut input, &serde_json::to_vec(&csharp_init(b)).unwrap()).unwrap();
        let mut out = Vec::new();
        let swap = || {
            let tmp = dir.path().join("swap");
            eitri::fs::copy(b, &other, &tmp).unwrap();
            eitri::fs::rename(b, &tmp, &path).unwrap();
            Ok(())
        };
        let code = serve_with(b, &path, "c-sharp", &sha, &mut &input[..], &mut out, &swap);
        assert_eq!(code, 0, "the swapped file was loaded, not the hashed one");
        let first = read_frame(&mut &out[..], 1 << 20).unwrap().unwrap();
        assert!(matches!(
            serde_json::from_slice::<Reply>(&first).unwrap(),
            Reply::Ready { .. }
        ));
    })
    .unwrap();
}
