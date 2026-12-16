use std::io::Write;

pub fn flush(mut f: std::fs::File) -> std::io::Result<()> {
    f.write_all(b"x")?;
    f.sync_all()?;
    f.sync_data()?;
    rustix::fs::fsync(&f)?;
    // not a flush: a method with an argument
    mirrors().sync_all(1);
    Ok(())
}

fn mirrors() -> M {
    M
}

struct M;

impl M {
    fn sync_all(&self, _n: u32) {}
}
