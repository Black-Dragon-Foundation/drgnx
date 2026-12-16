//! `eitri::sync`: the one flush of a file or a folder. A flush's effect is the disk's, so the oracle here is only what a
//! caller can see: a file and a folder flush without an error, a descriptor flushes, an async flush gives the file back,
//! and a missing folder is the error of its open.

use std::io::Write;

use eitri::sync;

#[test]
fn a_file_a_descriptor_and_a_folder_flush_without_an_error() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.log");
        let mut f = eitri::open_append(b, &path, Some(0o600)).unwrap();
        f.write_all(b"one\n").unwrap();
        sync::data(b, &f).unwrap();
        f.write_all(b"two\n").unwrap();
        sync::file(b, &f).unwrap();
        sync::fd(b, &f).unwrap();
        sync::dir(b, dir.path()).unwrap();
        assert_eq!(eitri::fs::read_to_string(b, &path).unwrap(), "one\ntwo\n");
    })
    .unwrap();
}

#[test]
fn a_missing_folder_is_the_error_of_its_open() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let err = sync::dir(b, dir.path().join("none")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    })
    .unwrap();
}

#[test]
fn an_async_flush_gives_the_file_back_with_its_bytes_on_the_disk() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.log");
        let mut f = eitri::open_append(b, &path, Some(0o600)).unwrap();
        f.write_all(b"x").unwrap();
        saman::block_on_current(async move {
            let f = sync::file_async(f).await.unwrap();
            let mut f = sync::data_async(f).await.unwrap();
            f.write_all(b"y").unwrap();
        });
        assert_eq!(eitri::fs::read_to_string(b, &path).unwrap(), "xy");
    })
    .unwrap();
}
