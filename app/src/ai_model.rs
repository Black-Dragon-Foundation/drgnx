//! The model of the AI text (docs/guide/completion.md, "AI text"): what the hub last said of it, for the row of
//! `completion.ai` on the settings page and for the word of the status bar. This module is the one writer of it. The hub
//! downloads nothing until [`crate::frame::App::ai_model_download`] names the bytes that the user saw.

use crate::frame::App;
use crate::link::Msg;
use runstav::methods::search::{AiRuns, TextModelAnswer};
use serde_json::{Value, json};
use std::time::Duration;

/// How long the hub has to answer. While a download runs it answers when the percent moves: a download that stands
/// still this long is not watched until the page is shown again.
const DEADLINE: Duration = Duration::from_secs(600);

/// What is known of the model.
#[derive(Default)]
pub(crate) struct AiModel {
    told: Option<TextModelAnswer>,
    /// A question is on its way.
    asking: bool,
}

/// What the row of `completion.ai` shows under its switch; every part that is empty is not shown.
#[derive(Default, PartialEq, Eq, Debug)]
pub(crate) struct Block {
    pub info: String,
    /// Why the last download failed: shown in the colour of an error.
    pub error: String,
    pub words: String,
    /// The bytes that are here, of those that come, in thousandths; none when there are none to show.
    pub done: Option<u32>,
    /// No download runs: the bar of what is here is grey.
    pub still: bool,
    pub button: String,
    /// The button stops the download.
    pub stops: bool,
    /// How the switch stands, where the model decides it; none: as the setting says.
    pub on: Option<bool>,
    /// The words beside the switch.
    pub on_words: String,
}

/// BYTES as the user reads a download's size, rounded to a tenth of a GB.
fn gb(bytes: u64) -> String {
    let tenths = bytes.saturating_add(50_000_000) / 100_000_000;
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

/// The percent of a download, rounded, from the thousandths of its bar.
fn percent(done: u32) -> u32 {
    (done + 5) / 10
}

/// The memory that the model takes on RUNS.
fn memory(runs: AiRuns) -> &'static str {
    match runs {
        AiRuns::Card => "Memory: about 2 to 3 GB of the graphics card, beside the search",
        AiRuns::Cpu => {
            "Memory: about 2 to 3 GB of the main memory, beside the search (drgnx can use no graphics card here)"
        }
        AiRuns::Nothing => {
            "Memory: drgnx can use no graphics card of this machine, so no AI text comes here"
        }
    }
}

fn thousandths(have: u64, of: u64) -> u32 {
    let part = have.min(of).saturating_mul(1000) / of.max(1);
    u32::try_from(part).unwrap_or(1000)
}

fn block_of(m: &TextModelAnswer) -> Block {
    if let Some(have) = m.have {
        return Block {
            words: format!("{} of {} from {}", gb(have), gb(m.bytes), m.source),
            done: Some(thousandths(have, m.bytes)),
            button: "Stop".to_owned(),
            stops: true,
            on: Some(true),
            on_words: "On, after the download".to_owned(),
            ..Block::default()
        };
    }
    if m.installed {
        return Block::default();
    }
    let here = m.here.map_or_else(String::new, |here| {
        format!("{} of {} are here.", gb(here), gb(m.bytes))
    });
    let kept = Block {
        words: here,
        done: m.here.map(|here| thousandths(here, m.bytes)),
        still: true,
        on: Some(false),
        ..Block::default()
    };
    match &m.error {
        Some(why) => Block {
            error: why.clone(),
            button: "Try again".to_owned(),
            ..kept
        },
        None => Block {
            info: format!(
                "Model: {} \u{00B7} {}\nDownload: {}, one time, from {}\n{}",
                m.name,
                m.licence,
                gb(m.bytes),
                m.source,
                memory(m.runs)
            ),
            button: format!("Download {} and turn on", gb(m.bytes)),
            ..kept
        },
    }
}

/// The word of the status bar; ON is the setting and OFF why the last question gave no text.
fn word(m: Option<&TextModelAnswer>, on: bool, off: Option<&str>) -> String {
    if let Some(m) = m
        && let Some(have) = m.have
    {
        return format!("AI: download {} %", percent(thousandths(have, m.bytes)));
    }
    if !on {
        return String::new();
    }
    match m {
        Some(m) if !m.installed && m.error.is_some() => "AI off: the download failed".into(),
        Some(m) if !m.installed => "AI off: not downloaded".into(),
        m => match off {
            Some(why) => format!("AI off: {}", why.strip_prefix("Off: ").unwrap_or(why)),
            None if m.is_some() => "AI on this computer".into(),
            None => String::new(),
        },
    }
}

impl App {
    /// The hub is asked what is so of the model; while it comes, the answer is the next percent of it. One question at
    /// a time.
    pub(crate) fn ai_model_ask(&mut self) {
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        if std::mem::replace(&mut self.ai_model.asking, true) {
            return;
        }
        let told = self.ai_model.told.as_ref();
        let seen = told.and_then(|m| Some(thousandths(m.have?, m.bytes) / 10));
        let pool = link.pool().clone();
        pool.spawn("app:ai-model", async move {
            let params = match seen {
                Some(seen) => json!({ "seen": seen }),
                None => json!({}),
            };
            let call =
                link.hub()
                    .call::<_, TextModelAnswer>("search/text-model", &params, DEADLINE);
            let got = call.await.ok();
            link.tell(Msg::AiModel(Box::new(got)));
        })
        .detach("a question ends with the hub's answer");
    }

    /// The model is asked for when nothing is known of it yet.
    pub(crate) fn ai_model_know(&mut self) {
        if self.ai_model.told.is_none() {
            self.ai_model_ask();
        }
    }

    /// The hub answered; whether something that shows changed.
    pub(crate) fn ai_model_told(&mut self, got: Option<&TextModelAnswer>) -> bool {
        self.ai_model.asking = false;
        let Some(got) = got else {
            return false;
        };
        let comes = got.have.is_some();
        let changed = self.ai_model.told.as_ref() != Some(got);
        self.ai_model.told = Some(got.clone());
        if comes {
            self.ai_model_ask();
        }
        if changed {
            self.sync_settings();
            self.sync_chrome();
        }
        changed
    }

    /// The user agreed to the download of what the row named.
    pub(crate) fn ai_model_download(&mut self) {
        let Some(m) = self.ai_model.told.as_ref() else {
            return;
        };
        let params: Value = json!({ "model": m.model, "consent": { "bytes": m.bytes } });
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        let pool = link.pool().clone();
        self.ai_model.asking = true;
        pool.spawn("app:ai-download", async move {
            let call = link
                .hub()
                .call::<_, Value>("search/model-download", &params, DEADLINE);
            let failed = call.await.err();
            let asked =
                link.hub()
                    .call::<_, TextModelAnswer>("search/text-model", &json!({}), DEADLINE);
            let mut got = asked.await.ok();
            // a refused download says why on the row
            if let (Some(got), Some(failed)) = (got.as_mut(), failed) {
                got.error = Some(failed.to_string());
            }
            link.tell(Msg::AiModel(Box::new(got)));
        })
        .detach("a download is asked for once");
    }

    /// The user stops the download: what came stays.
    pub(crate) fn ai_model_stop(&mut self) {
        let Some(m) = self.ai_model.told.as_ref() else {
            return;
        };
        let params: Value = json!({ "model": m.model });
        let Some(link) = self.link.clone().filter(|l| l.connection().is_some()) else {
            return;
        };
        let pool = link.pool().clone();
        pool.spawn("app:ai-stop", async move {
            let call = link
                .hub()
                .call::<_, Value>("search/model-download-stop", &params, DEADLINE);
            // the question that waits for the next percent answers when the download ends
            if let Err(e) = call.await {
                tracing::warn!("the download was not stopped: {e}");
            }
        })
        .detach("a stop is asked for once");
    }

    /// The pages and the status bar show TOLD as the hub's answer, for a picture.
    pub(crate) fn scene_ai(&mut self, told: TextModelAnswer) {
        self.ai_model.told = Some(told);
        self.sync_settings();
        self.sync_chrome();
    }

    /// What the row of `completion.ai` shows under its switch.
    pub(crate) fn ai_block(&self) -> Block {
        let m = self.ai_model.told.as_ref();
        m.map(block_of).unwrap_or_default()
    }

    /// The word of the status bar; empty: there is none.
    pub(crate) fn ai_word(&self) -> String {
        word(self.ai_model.told.as_ref(), self.ai_on(), self.ai_off())
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: unit

    use super::*;

    fn model(installed: bool, have: Option<u64>, error: Option<&str>) -> TextModelAnswer {
        TextModelAnswer {
            model: "m".into(),
            name: "M".into(),
            licence: "Apache-2.0".into(),
            source: "huggingface.co".into(),
            bytes: 1_650_000_000,
            installed,
            have,
            error: error.map(str::to_owned),
            here: None,
            runs: AiRuns::Card,
        }
    }

    #[test]
    fn the_row_names_the_download_before_it_and_how_far_it_is() {
        let b = block_of(&model(false, None, None));
        assert_eq!(
            b.info,
            "Model: M \u{00B7} Apache-2.0\nDownload: 1.7 GB, one time, from huggingface.co\n\
             Memory: about 2 to 3 GB of the graphics card, beside the search"
        );
        assert_eq!(b.button, "Download 1.7 GB and turn on");
        assert_eq!(b.on, Some(false));
        let b = block_of(&model(false, Some(660_000_000), None));
        assert_eq!((b.done, b.stops, b.on), (Some(400), true, Some(true)));
        assert_eq!(b.words, "0.7 GB of 1.7 GB from huggingface.co");
        assert_eq!(b.on_words, "On, after the download");
        let mut failed = model(false, None, Some("huggingface.co did not answer."));
        failed.here = Some(660_000_000);
        let b = block_of(&failed);
        assert_eq!(b.error, "huggingface.co did not answer.");
        assert_eq!(b.words, "0.7 GB of 1.7 GB are here.");
        assert_eq!(
            (b.button.as_str(), b.still, b.done),
            ("Try again", true, Some(400))
        );
        assert_eq!(block_of(&model(true, None, None)), Block::default());
    }

    #[test]
    fn the_status_bar_says_why_there_is_no_text() {
        let here = model(true, None, None);
        assert_eq!(word(Some(&here), false, None), "");
        assert_eq!(word(Some(&here), true, None), "AI on this computer");
        assert_eq!(
            word(Some(&here), true, Some("Off: on battery")),
            "AI off: on battery"
        );
        let gone = model(false, None, None);
        assert_eq!(word(Some(&gone), true, None), "AI off: not downloaded");
        let coming = model(false, Some(825_000_000), None);
        assert_eq!(word(Some(&coming), false, None), "AI: download 50 %");
    }
}
