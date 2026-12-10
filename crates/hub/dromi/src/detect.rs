//! The sandbox a launch runs in: the tier whose check passes here.

use crate::{CHECK_TIMEOUT, check_blocking, helper};
use eykt::clock;
use gleipnir::{Refusal, Rule, Sandbox, Tier};
use std::path::Path;

/// The sandbox a launch runs in: the full tier when its check passes (the doctor's check: the real invocation around
/// a probe, so a bwrap that is present but cannot run, as in a container, does not count), else the reduced tier
/// when its check passes, else a refusal with the full tier's reason and fix.
pub async fn detect() -> Result<Sandbox, Refusal> {
    let helper = saman::blocking::FS
        .run("dromi-helper", helper)
        .await
        .map_err(|e| refusal(&format!("the helper's own path: {e}")))?
        .map_err(|e| refusal(&format!("the helper's own path: {e}")))?;
    // asked at every launch (fresh over cached: a bubblewrap installed or lost since is seen); the probe's status is read
    // blocking: on a thread and a runtime of its own, never a hub worker
    let tier = pick(|tier| async move {
        clock::blocking(move |b| check_blocking(b, tier, None, CHECK_TIMEOUT))
            .await
            .unwrap_or_else(|e| gleipnir::check::Check::failed(format!("the check: {e}"), None))
    })
    .await?;
    let sb = saman::blocking::FS
        .run("dromi-detect", move |b| {
            Sandbox::detect(b, tier, helper, None)
        })
        .await
        .map_err(|e| refusal(&format!("the sandbox's detect: {e}")))??;
    #[cfg(target_os = "macos")]
    let sb = sb.with_mac(
        saman::blocking::FS
            .run("dromi-mac-context", |b| crate::mac_context(b))
            .await
            .unwrap_or_default(),
    );
    Ok(sb)
}

/// The tier [`detect`] takes, given the check of a tier: the full one, else the reduced one, else the refusal (the
/// full tier's reason and fix, as `ratatoskr sandbox check` and the doctor say them).
pub async fn pick<F, Fut>(check: F) -> Result<Tier, Refusal>
where
    F: Fn(Tier) -> Fut,
    Fut: std::future::Future<Output = gleipnir::check::Check>,
{
    let full = check(Tier::Full).await;
    if full.ok {
        return Ok(Tier::Full);
    }
    if check(Tier::Reduced).await.ok {
        return Ok(Tier::Reduced);
    }
    let mut message = format!(
        "no sandbox can start here: {}",
        full.reason.as_deref().unwrap_or("unknown")
    );
    if let Some(fix) = &full.fix {
        message.push_str(&format!(" (fix: {fix})"));
    }
    Err(Refusal {
        rule: Rule::Setup,
        path: None,
        message,
    })
}

/// A refusal for something malformed about the launch itself.
pub fn refusal(message: &str) -> Refusal {
    Refusal {
        rule: Rule::Malformed,
        path: None,
        message: message.to_string(),
    }
}

/// A refusal for a setup problem at PATH.
pub fn setup_at(path: &Path, message: &str) -> Refusal {
    Refusal {
        rule: Rule::Setup,
        path: Some(path.to_path_buf()),
        message: format!("{}: {message}", path.display()),
    }
}
