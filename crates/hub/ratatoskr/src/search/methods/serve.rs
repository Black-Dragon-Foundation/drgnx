//! The vector server's three methods (`embed/serve-start`, `embed/serve-stop`, `embed/serve-token`). A child of
//! [`super`] so it reads the hub's state as the other methods do.

use super::{Hub, error, internal};
use crate::front::Front;
use crate::search as s;
use crate::search::DocEmbedder;
use runstav::methods::search as w;
use runstav::paths;
use runstav::wire::{Error, ErrorCode};
use std::sync::Arc;

impl Hub {
    /// `embed/serve-start`: this machine's caches and its local embedders (the engine, the built-in model) served.
    pub(super) async fn serve_start(
        &self,
        front: &Front,
        p: w::ServeStartParams,
    ) -> Result<w::ServeAnswer, Error> {
        let listen: std::net::SocketAddr = p.listen.parse().map_err(|e| {
            error(
                ErrorCode::InvalidParams,
                format!("ADDR:PORT: {e}"),
                Some("listen"),
            )
        })?;
        let mut serving = self.serve.lock().await;
        if let Some(r) = serving.take() {
            r.stop();
        }
        let dirs = self.dirs()?;
        let state = paths::state_dir(&dirs.env);
        let mut embedders: Vec<Arc<dyn DocEmbedder>> = Vec::new();
        if let Some((_, e)) = self.engine(front).await {
            embedders.push(e);
        }
        if Self::builtin_on(front)
            && let Some(b) = self.builtin().await
        {
            embedders.push(b);
        }
        let serve = Arc::new(
            crate::embed_serve::CacheServe::new(s::caches::Caches::shared(&state), embedders)
                .with_ledger(front.gate.ledger()),
        );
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
        *serving = Some(running);
        Ok(answer)
    }

    pub(super) async fn serve_stop(&self) -> bool {
        match self.serve.lock().await.take() {
            Some(r) => {
                r.stop();
                true
            }
            None => false,
        }
    }

    pub(super) async fn serve_token(&self) -> Result<w::ServeToken, Error> {
        let serving = self.serve.lock().await;
        let r = serving.as_ref().ok_or_else(|| {
            error(
                ErrorCode::InvalidParams,
                "no vector server runs: embed serve --listen first",
                None,
            )
        })?;
        Ok(w::ServeToken {
            token: hulda::Secret::new(r.new_token().map_err(internal)?),
        })
    }
}
