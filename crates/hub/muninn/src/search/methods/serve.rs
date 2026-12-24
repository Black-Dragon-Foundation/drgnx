//! The vector server's three methods (`embed/serve-start`, `embed/serve-stop`, `embed/serve-token`). A child of
//! [`super`] so it reads the hub's state as the other methods do.

use super::{Hub, error, internal};
use crate::host::Host;
use crate::search::{DocEmbedder, kept};
use runstav::methods::search as w;
use runstav::paths;
use runstav::wire::{Error, ErrorCode};
use serde_json::json;
use std::sync::Arc;

impl Hub {
    /// `embed/serve-start`: this machine's caches and its local embedders (the engine, the built-in model) served.
    pub(super) async fn serve_start(
        &self,
        host: &dyn Host,
        p: w::ServeStartParams,
    ) -> Result<w::ServeAnswer, Error> {
        let listen: std::net::SocketAddr = p.listen.parse().map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("ADDR:PORT: {e}"),
                Some("listen"),
            )
        })?;
        // the server that runs stops first: its port is the one asked for again
        let earlier = saman::lock(&self.serve).take();
        if let Some(r) = earlier {
            r.stop();
        }
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        let mut embedders: Vec<Arc<dyn DocEmbedder>> = Vec::new();
        if let Some((_, e)) = self.engine_bulk(host).await {
            embedders.push(e);
        }
        if Self::builtin_on(host)?
            && let Some(b) = self.builtin().await
        {
            embedders.push(b);
        }
        let mut serve = crate::embed_serve::CacheServe::new(dirs.caches.clone(), embedders);
        if let Some(spend) = self.spend() {
            serve = serve.with_ledger(spend);
        }
        let serve = Arc::new(serve);
        let (running, token) = crate::embed_serve::start(
            crate::embed_serve::ServeSpec {
                listen,
                plain: p.plain == Some(true),
                no_embed: p.no_embed == Some(true),
                dir: state.join("embed-serve"),
            },
            serve,
        )
        .await
        .map_err(|e| error(ErrorCode::InvalidParams, e, Some("listen")))?;
        let answer = w::ServeAnswer {
            url: running.url().to_owned(),
            cert_sha256: running.cert_sha256().map(str::to_owned),
            token,
        };
        // a start that raced this one and bound first is the one that stops: the later start is the server that runs
        let raced = saman::lock(&self.serve).replace(running);
        if let Some(r) = raced {
            r.stop();
        }
        // the link to the hub ended meanwhile: its step found no server to end
        if let Err(e) = self.may_answer() {
            self.serve_end();
            return Err(e);
        }
        kept::put_serving(&dirs.kept, &p.listen).await;
        Ok(answer)
    }

    /// `embed/serve-stop`: the user wants no vector server any more; false when none ran.
    pub(super) async fn serve_stop(&self) -> Result<bool, Error> {
        kept::take_serving(&self.dirs()?.kept).await;
        Ok(self.serve_end())
    }

    /// The vector server that the process before this one had on is off, and stays off: another machine may use it, so the
    /// user is told.
    pub(crate) async fn serve_was_on(&self, host: &dyn Host) {
        let Ok(dirs) = self.dirs() else {
            return;
        };
        let Some(listen) = kept::take_serving(&dirs.kept).await else {
            return;
        };
        let text = format!(
            "The search started again, so the vector server on {listen} is off. `ratatoskr embed serve --listen {listen}` starts it."
        );
        tracing::warn!("{text}");
        let notice = json!({
            "source": "hub",
            "level": "warning",
            "key": "search-vector-server-off",
            "text": text,
        });
        host.broadcast("notice", notice);
    }

    /// The vector server ends; false when none ran.
    pub(super) fn serve_end(&self) -> bool {
        let running = saman::lock(&self.serve).take();
        match running {
            Some(r) => {
                r.stop();
                true
            }
            None => false,
        }
    }

    pub(super) async fn serve_token(&self) -> Result<w::ServeToken, Error> {
        let minter = saman::lock(&self.serve)
            .as_ref()
            .map(crate::embed_serve::Running::minter)
            .ok_or_else(|| {
                error(
                    ErrorCode::InvalidParams,
                    "no vector server runs: embed serve --listen first",
                    None,
                )
            })?;
        Ok(w::ServeToken {
            token: hulda::Secret::new(minter.new_token_async().await.map_err(internal)?),
        })
    }
}
