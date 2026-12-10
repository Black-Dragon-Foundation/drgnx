//! A session's scratch dir.

use crate::detect::{refusal, setup_at};
use gleipnir::Refusal;
use runstav::paths::{self, Env};
use std::path::PathBuf;

/// A session's scratch dir, `<tmp>/drgnx-scratch-UID/SID`.  It is not in the session dir: that one is
/// bound read-only and nothing else may lie in it (Gleipnir's rule 5).
pub fn scratch_path(env: &Env, sid: &str) -> PathBuf {
    crate::tmp_dir(env)
        .join(format!("drgnx-scratch-{}", env.uid))
        .join(sid)
}

/// [`scratch_path`], made private (the session id is checked like the session dir's).
pub fn scratch_dir(b: &saman::Blocking, env: &Env, sid: &str) -> Result<PathBuf, Refusal> {
    // The same name check as the session dir's.
    paths::session_dir(env, &paths::socket_path(b, env), sid)
        .map_err(|e| refusal(&format!("session id: {e}")))?;
    let root = crate::tmp_dir(env).join(format!("drgnx-scratch-{}", env.uid));
    let dir = root.join(sid);
    for d in [&root, &dir] {
        paths::private_dir(b, d).map_err(|e| setup_at(d, &e.to_string()))?;
    }
    Ok(dir)
}
