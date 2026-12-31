//! One call of the graph store (`graph/*`, `tasks/*`), and of a card's answer: what the call moved in a mirror is
//! told after the method answered.

use std::sync::{Arc, Mutex};

use runstav::methods::Params;
use runstav::registry::Method;
use runstav::wire::{Error, ErrorCode};
use serde_json::Value;

use super::{Front, unserved};
use crate::dispatch::Caller;

impl Front {
    pub(crate) async fn graph_call(
        &self,
        caller: &Caller,
        p: Params,
        method: &Method,
    ) -> Result<Value, Error> {
        // a card's answer that moves a mirror tells it (`mirror-state`), broadcast once the method answered
        let told: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let emit: stjorn::records::worker::Emit = {
            let told = told.clone();
            Arc::new(move |name: &str, body| saman::lock(&told).push((name.to_owned(), body)))
        };
        let of_deny_list = matches!(p, Params::GraphPrivacy(_));
        // a command that was held in memory only is gone after a restart: nobody can allow what nobody can read
        let lost = match &p {
            Params::CardsSettle(c) if c.choice.as_str() == "allow" => match i64::try_from(c.card) {
                Ok(id) => self.core.matrix.command_lost(&self.writer, id).await,
                Err(_) => false,
            },
            _ => false,
        };
        let answer = if lost {
            Err(Error::new(
                ErrorCode::NotAllowed,
                "The command is no longer known. Start the job again.",
            ))
        } else {
            crate::graph::serve(
                &self.writer,
                &self.tools,
                stjorn::graph::Moves {
                    emit: Some(&emit),
                    lane: Some(self.core.records.lane()),
                },
                self.dirs.get(),
                &self.settings,
                caller,
                p,
            )
            .await
            .unwrap_or_else(|_| unserved(method))
        };
        // the user's answer comes when what they keep out is out of the open projects
        if of_deny_list && answer.is_ok() {
            self.search.deny_followed().await;
        }
        for (name, body) in std::mem::take(&mut *saman::lock(&told)) {
            self.broadcast(&name, body);
        }
        answer
    }
}
