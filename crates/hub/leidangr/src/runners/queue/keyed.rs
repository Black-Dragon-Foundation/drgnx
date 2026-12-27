//! The keys of the attempts on runners (docs/develop/hub.md, "Runners: keys"): sent after `started`, their logs taken in
//! again only through a mask of all of them, and the end of a job that does not get one.

use super::super::attempts::AttemptState;
use super::super::keys::Look;
use super::*;
use runstav::methods::runners::KeyPurpose;
use secrecy::SecretString;

/// An attempt on a runner, and why its job does not get a key.
pub(super) struct Refused {
    pub(super) runner: String,
    pub(super) r: JobRef,
    pub(super) why: String,
}

/// An attempt with keys whose log has no mask.
struct Unmasked {
    runner: String,
    r: JobRef,
    keys: Vec<String>,
    /// Its log waits for the keys; false: it has not started, or its runner is away.
    waits: bool,
}

impl Queue {
    /// PAIRS held from now on, then [`Queue::keys_came_in`]. The names now held.
    pub(super) fn take_keys_in(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        pairs: impl IntoIterator<Item = (String, SecretString)>,
        now: u64,
    ) -> Vec<String> {
        let held = self.keys.take(pairs);
        self.keys_came_in(b, st, now);
        held
    }

    /// The keys changed: one came, or the hub refused one, or what was leased is no longer good. Started attempts still
    /// waiting for a key get it now; a keyed attempt whose log waited for its keys (a restart) is attached again from
    /// where the hub's copy ends; and the job of an attempt that does not get one ends.
    pub(super) fn keys_came_in(&self, b: &saman::Blocking, st: &mut Core, now: u64) {
        let mut refused = vec![];
        let waiting: Vec<(String, u32)> = st.keyed.keys().cloned().collect();
        for (job, attempt) in waiting {
            refused.extend(self.send_keys(st, &job, attempt, now));
        }
        for u in self.unmasked(st) {
            match self.masked_from(b, st, &u.r, &u.keys) {
                Ok(Some(log_offset)) => {
                    if let Some(rr) = st.runners.get(&u.runner) {
                        rr.session.send(Frame::Attach { r: u.r, log_offset });
                    }
                }
                // new names drop what was asked for: it is asked again
                Ok(None) if u.waits && self.keys.is_leased() => {
                    if let Err(why) = self.want_for_log(st, &u.runner, &u.r, &u.keys) {
                        refused.push(Refused {
                            runner: u.runner,
                            r: u.r,
                            why,
                        });
                    }
                }
                Ok(None) => {}
                Err(why) => refused.push(Refused {
                    runner: u.runner,
                    r: u.r,
                    why,
                }),
            }
        }
        let mut out = vec![];
        for no in refused {
            self.keyless(b, st, &no, now, &mut out);
        }
        st.outbox.append(&mut out);
    }

    /// The live jobs' attempts with keys whose log has no mask yet: the current ones, and in the jobs service the late
    /// ones too, as a lease can come at any time.
    fn unmasked(&self, st: &Core) -> Vec<Unmasked> {
        let late_too = self.keys.is_leased();
        let masked = self.redactors();
        st.attempts
            .attempts()
            .filter_map(|((job, n), a)| {
                let late = late_too && a.state == AttemptState::Requeued;
                if !(a.state.open() || late) || masked.contains_key(&(job.clone(), *n)) {
                    return None;
                }
                let keys = st.job(job)?.place.keys;
                (!keys.is_empty()).then(|| Unmasked {
                    runner: a.runner.clone(),
                    r: JobRef {
                        job: job.clone(),
                        attempt: *n,
                        nonce: a.nonce,
                    },
                    keys,
                    waits: late || a.state == AttemptState::Running,
                })
            })
            .collect()
    }

    /// Where the log of attempt R, with the keys NAMES, is taken in from, behind a mask of all of them; none while one
    /// is not here. An error: one that its job does not get, and why.
    pub(super) fn masked_from(
        &self,
        b: &saman::Blocking,
        st: &Core,
        r: &JobRef,
        names: &[String],
    ) -> Result<Option<u64>, String> {
        let all = self.keys.all(&r.job, names);
        let all = all.map_err(|e| e.message().to_string())?;
        Ok(all.and_then(|values| self.new_redactor(b, st, r, &values, true)))
    }

    /// The log of attempt R on RUNNER waits for the keys NAMES: they are asked for. An error: its runner may not have
    /// them, so nobody is asked.
    pub(super) fn want_for_log(
        &self,
        st: &Core,
        runner: &str,
        r: &JobRef,
        names: &[String],
    ) -> Result<(), String> {
        let trust = st.runners.get(runner).map(|rr| rr.r.trust);
        if trust.is_some_and(|t| !keys::trust_ok(names, t, &[])) {
            return Err(format!(
                "runner {runner} may not get the keys {}",
                names.join(", ")
            ));
        }
        self.keys.want(&r.job, names, KeyPurpose::Job);
        Ok(())
    }

    /// Attempt R on RUNNER started: its job's keys go to it now. None get there of a job that does not get one: it ends.
    pub(super) fn started_keyed(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        r: &JobRef,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        st.keyed.entry((r.job.clone(), r.attempt)).or_default();
        if let Some(no) = self.send_keys(st, &r.job, r.attempt, now) {
            self.keyless(b, st, &no, now, out);
        }
    }

    /// Sends JOB's started attempt ATTEMPT the keys it hasn't had yet (those that are here), and masks each in its log.
    /// The attempt, when its job does not get one of them.
    fn send_keys(&self, st: &mut Core, job: &str, attempt: u32, now: u64) -> Option<Refused> {
        let Some(q) = st.job(job) else {
            st.keyed.remove(&(job.to_string(), attempt));
            return None;
        };
        let names = q.place.keys;
        let runner = q.phase.runner().map(String::from)?;
        let r = JobRef {
            job: job.to_string(),
            attempt,
            nonce: st.attempts.attempt(job, attempt)?.nonce,
        };
        let sent = st
            .keyed
            .get(&(job.to_string(), attempt))
            .cloned()
            .unwrap_or_default();
        let want: Vec<String> = names.into_iter().filter(|n| !sent.contains(n)).collect();
        if want.is_empty() {
            return None;
        }
        let rr = st.runners.get(&runner)?;
        let link = |f: Frame| rr.session.send(f);
        // masked before it can reach the job, so before it can reach its log
        let mask = |v: &SecretString| {
            if let Some(rd) = self.redactors().get_mut(&(job.to_string(), attempt)) {
                rd.r.add(v);
            }
        };
        let to = keys::KeysTo {
            link: &link,
            mask: &mask,
            runner: &runner,
            trust: rr.r.trust,
            allowed: &[],
        };
        let out = keys::send(to, &r, &want, &self.keys, now);
        if let Some(why) = out.refused {
            tracing::warn!("runners: {job}: {why}");
        }
        st.keyed
            .entry((job.to_string(), attempt))
            .or_default()
            .extend(out.sent);
        let why = self
            .keys
            .all(job, &out.missing)
            .err()?
            .message()
            .to_string();
        Some(Refused { runner, r, why })
    }

    /// The job of the attempt NO does not get a key: the attempt stops there and the job ends with the reason, as it
    /// would wait for ever. A late attempt has no job to end: its log, which nobody can mask, is let go.
    pub(super) fn keyless(
        &self,
        b: &saman::Blocking,
        st: &mut Core,
        no: &Refused,
        now: u64,
        out: &mut Vec<Outcome>,
    ) {
        let Refused { runner, r, why } = no;
        if st.attempts.frame_ok(runner, r) != Some(false) {
            self.redactors().remove(&(r.job.clone(), r.attempt));
            st.attempts.drop_late(&r.job, r.attempt);
            st.refresh_routes(&r.job);
            return;
        }
        let class = forseti::classify::infra::KEY_NOT_DELIVERED;
        let detail = format!("{class}: {why}");
        tracing::warn!("runners: {}: {detail}", r.job);
        self.end_redaction(st, runner, r);
        let (path, line) = (
            log_file(&self.exec_root, r, false),
            format!("drgnx: infra: {detail}\n"),
        );
        Self::file_effect(
            st,
            "the line of a key that did not come",
            move |b| say_in_log(b, &path, &line),
            None,
        );
        if let Some(rr) = st.runners.get(runner) {
            rr.session.send(Frame::Cancel { r: r.clone() });
        }
        Self::disk_run_ended(st, &r.job, now);
        // the hub ends the attempt itself: no fault of its runner, so no strike
        let verdict = forseti::Verdict::Infra(class.into());
        st.attempts.step(
            now,
            AEvent::Finished {
                runner: runner.clone(),
                r: r.clone(),
                result: json!({ "verdict": verdict }),
            },
        );
        let fx = st.apply(
            &r.job,
            jb::Event::Verdict {
                attempt: verdict.clone(),
                verdict,
                ran_on: None,
                failure: Some(jb::Failure::Infra {
                    class: class.into(),
                    detail,
                }),
                cache: None,
                phases: vec![],
            },
            now,
        );
        self.carry(b, st, fx, None, now, out);
    }

    /// The value of JOB's deploy key NAME for RUNNER. When it is not here the commit goes there another way, and the user
    /// reads why; one that nobody holds yet is asked for.
    pub(super) fn origin_value(
        &self,
        job: &str,
        runner: &str,
        name: String,
    ) -> Option<(String, SecretString)> {
        let why = match self.keys.look(job, &name, KeyPurpose::Origin) {
            Look::Here(v) => return Some((name, v)),
            Look::Refused(why) => why,
            Look::Missing => {
                self.keys
                    .want(job, std::slice::from_ref(&name), KeyPurpose::Origin);
                if !self.keys.is_leased() {
                    return None;
                }
                "it has not come yet".to_string()
            }
        };
        let text = format!("job {job} on {runner}: {}", origin_not_used(&name, &why));
        tracing::warn!("runners: {text}");
        self.keys.tell_event(
            "notice",
            json!({
                "source": "hub",
                "level": "warning",
                "key": format!("runners-origin-key-{job}"),
                "life": "event",
                "text": text,
            }),
        );
        None
    }

    /// The line at the end of JOB's log that says why its deploy key was refused.
    pub(super) fn origin_line(&self, st: &Core, job: &str) -> Option<String> {
        let name = st.job(job)?.place.origin_key?;
        match self.keys.look(job, &name, KeyPurpose::Origin) {
            Look::Refused(why) => Some(format!("drgnx: {}\n", origin_not_used(&name, &why))),
            Look::Here(_) | Look::Missing => None,
        }
    }
}

/// The hub's own LINE at the end of the log PATH. A job that printed nothing has no folder yet: it is made.
pub(super) fn say_in_log(b: &saman::Blocking, path: &std::path::Path, line: &str) {
    let folder = path.parent().unwrap_or(path);
    let said =
        eitri::fs::create_dir_all(b, folder).and_then(|()| append_end(b, path, line.as_bytes()));
    if let Err(e) = said {
        tracing::warn!("runners: {}: {e}", path.display());
    }
}

fn origin_not_used(name: &str, why: &str) -> String {
    format!(
        "the deploy key {name} (`runners.origin-key`) was not used, the commit went from here: {why}"
    )
}
