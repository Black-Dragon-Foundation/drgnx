use super::*;

impl Inner {
    /// The `podman run` of a container job.  The container is the sandbox, so the starter's Gleipnir spec is not used;
    /// the hub pulls the image first, the job never does.
    /// The cgroup folder of local job ID's slice, for the progress guard: the test hook's, else its
    /// `drgnx-job-<id>.slice` when systemd runs the jobs; none: no slice to read.
    pub(super) async fn guard_slice_dir(&self, id: &str) -> Option<PathBuf> {
        if let Some(f) = &self.hooks.guard_slice {
            return f(id);
        }
        #[cfg(target_os = "linux")]
        if self.hooks.systemd {
            let job = id.to_owned();
            return crate::clock::blocking(move |b| crate::runners::local::job_slice_dir(b, &job))
                .await
                .inspect_err(|e| tracing::warn!("exec: job {id}: its slice was not found: {e}"))
                .ok();
        }
        None
    }

    /// The process that leads job ID's unit, looked up by the unit's fixed name: the test hook's, else the scope under
    /// this process's user manager when systemd runs the jobs; none: no unit lives.
    pub(super) fn scope_leader(&self, b: &saman::Blocking, id: &str) -> Option<(i32, u64)> {
        if let Some(f) = &self.hooks.scope_of {
            return f(id);
        }
        if self.hooks.systemd {
            return unit::scope_leader(b, id);
        }
        None
    }

    /// The progress guard over local job ID (its slice and log) under limits L: the stop, when a rule is hit; it
    /// reads every [`pguard::period_s`].
    pub(super) async fn guard(&self, id: &str, l: GuardLimits) -> pguard::Stop {
        let slice = self.guard_slice_dir(id).await;
        let logs = vec![self.dir(id).join("log")];
        let t0 = crate::clock::now();
        let period = Duration::from_secs(pguard::period_s(&l));
        // the slice's files and the log are read on the FS class (a failed hand-off keeps the last reading)
        let read = |at: Duration, before: pguard::Reading| {
            let (slice, logs) = (slice.clone(), logs.clone());
            async move {
                saman::blocking::FS
                    .run("leidangr-guard-read", move |b| {
                        pguard::read(b, at, slice.as_deref(), &logs, &before)
                    })
                    .await
                    .unwrap_or(before)
            }
        };
        let mut last = read(Duration::ZERO, pguard::Reading::default()).await;
        let mut t = pguard::Tracker::new(last);
        // the guard's reading: the slice's use and the log's growth announce nothing, so it is a lease with a limit:
        // the job's time box (and one period, so the tracker's own wall rule, read at the limit, speaks first)
        let mut due = stund::Lease::new(
            "a job's slice and log announce no progress",
            period,
            Duration::from_secs(l.wall_s) + period,
        );
        loop {
            if due.tick().await.is_err() {
                return pguard::Stop {
                    rule: pguard::Rule::Wall,
                    minutes: l.wall_s / 60,
                    cpu: None,
                };
            }
            let at = crate::clock::now() - t0;
            last = read(at, last).await;
            if let Some(s) = t.see(last, &l) {
                return s;
            }
            // CPU above the floor is life: the quiet mark reads it (the hub's own supervision, no frame)
            if t.busy(&l)
                && let Err(e) = self.queue.cpu_seen(id, now() as u64).await
            {
                tracing::debug!(
                    "exec: job {id}: its CPU reading was not kept: {}",
                    e.message()
                );
            }
            let v = t.view(&l);
            self.queue.set_guard_line(
                id,
                Some(crate::runners::waits::guard_line(
                    id, v.silent_s, v.cpu_pct, v.left_s,
                )),
            );
            if let Some(h) = &self.hooks.guard_read {
                h(id).await;
            }
        }
    }

    /// This machine's podman, for a container job placed here. Placement decides where those run (`runners::queue`:
    /// none is placed on a machine whose runner probe has no podman), so a miss here is the hub's own fault, not the
    /// user's: no hint.
    fn podman(&self) -> Result<PathBuf, Refusal> {
        self.hooks.podman.clone().ok_or_else(|| {
            setup("no podman here, yet a container job was placed here (a hub fault)")
        })
    }

    async fn container_spec(
        &self,
        id: &str,
        dir: &Path,
        spec: &ExecSpec,
        keyed: Option<&KeySocket>,
    ) -> Result<(draugr::Spec, Option<net::JobNetwork>), Refusal> {
        let job = spec.container.as_ref().expect("a container job");
        let podman = self.podman()?;
        let mut caps = job.caps.clone();
        let owner = saman::blocking::FS
            .run("leidangr-owner-tag", container::owner_tag)
            .await
            .map_err(|e| setup(format!("the hub's owner tag is not read: {e}")))?;
        // the attempt this launch is, as the job store has it since before the launch
        let attempt = match self.queue.job(id).await {
            Ok(Some(j)) => j.attempt,
            Ok(None) => return Err(setup("the job store does not hold the job")),
            Err(e) => return Err(setup(format!("the job's attempt: {}", e.message()))),
        };
        // the mount is the session's worktree, never a folder the request names; the command runs in its CWD inside
        let worktree = spec.worktree.clone().unwrap_or_else(|| spec.cwd.clone());
        let subdir = spec
            .cwd
            .strip_prefix(&worktree)
            .map(Path::to_path_buf)
            .map_err(|_| refusal("the job's folder is outside its worktree"))?;
        // the image is the allow-list's
        let (image, reference) = (
            job.image.as_str().into(),
            container::resolve(&caps, &job.image)?.to_string(),
        );
        let req = container::ContainerReq {
            features: vec![],
            image,
            argv: spec.argv.clone(),
            worktree,
            subdir,
            job: id.to_string(),
            net: job.net.is_some(),
            // each key in the variable of its name, as for a command job
            keys: keyed.map(|k| container::KeyMounts {
                helper: k.bin.clone(),
                vars: spec
                    .place
                    .keys
                    .iter()
                    .map(|n| (n.clone(), n.clone()))
                    .collect(),
            }),
            // a container job writes its session's worktree
            runner: None,
        };
        let p = podman.clone();
        let shell = self.hooks.shell_env.clone();
        // A granted network, or keys, is this job's relay: its sidecar (joined with the host checks and the image pull)
        // and its proxy (for keys alone, with no host allowed), started before the job; a keyed job's key streams are
        // answered from the hub's keys.  One that cannot be given refuses the job.
        let mut relay = None;
        if job.net.is_some() || keyed.is_some() {
            let n = job.net;
            let px_dir = self
                .hooks
                .px_dir
                .clone()
                .ok_or_else(|| setup("the relay's binaries were not found next to the hub"))?;
            let at = net::RelayHost {
                attempt,
                shell: &shell,
                podman: &podman,
                px_dir: &px_dir,
                owner_tag: &owner,
            };
            let grant = net::RelayGrant {
                net: n,
                hosts: &caps.net_hosts,
                pins: &caps.pins,
                web: net::job_web(self.hooks.nevers.as_ref()).await,
                keys: keyed.map(|k| {
                    Arc::new(keys::Source(k.keys.clone())) as Arc<dyn ferja::owner::KeySource>
                }),
            };
            let (mut jn, job_net) =
                net::prepare_net(id, at, grant, &reference, &dir.join("log")).await?;
            caps.proxy = Some(job_net);
            // a session's job asks for a host port on a card; the session's grants apply live
            if let (Some(_), Starter::Session(sid), Some(cards), Some(events)) =
                (n, &spec.starter, &self.hooks.cards, jn.take_events())
            {
                let web = jn.web().clone();
                let task = super::hostgrants::start(cards.as_ref(), id, sid, web, events)
                    .await
                    .0;
                jn.set_asker(task);
            }
            relay = Some(jn);
        } else {
            // caps podman cannot enforce refuse the job: a container without its limits is never run
            crate::clock::blocking(move |b| {
                container::check_limits(b, &shell, &p, Duration::from_secs(30))?;
                container::ensure_image(b, &shell, &p, &reference, container::PULL_TIMEOUT)
            })
            .await
            .map_err(|e| setup(format!("pulling the image: {e}")))??;
        }
        // the container runs in the job's slice beside its scope, so the slice holds all the job uses
        let slice = self.hooks.systemd.then(|| unit::job_slice_name(id));
        let args = match container::argv(&req, &caps, &owner, slice.as_deref()) {
            // the container is beside the job's scope, so the scope's own end does not reach it: podman holds its limit
            Ok(a) => {
                let a = container::of_attempt(a, attempt);
                match spec.time_box() {
                    Some(t) => container::ended_after(a, unit::box_limit_s(t)),
                    None => a,
                }
            }
            Err(e) => {
                if let Some(r) = relay {
                    r.end().await;
                }
                return Err(e);
            }
        };
        Ok((
            draugr::Spec {
                program: podman,
                args,
                env: container::podman_env(&self.hooks.shell_env),
                cwd: Some(spec.cwd.clone()),
                stdin_null: true,
                pass_fds: vec![],
                new_session: false,
            },
            relay,
        ))
    }

    /// Job ID's key socket (in DIR, or its session's folder), answered from the hub's keys, and `drgnx-key`.
    fn key_socket(
        &self,
        b2: &saman::Blocking,
        id: &str,
        dir: &Path,
        spec: &ExecSpec,
    ) -> Result<KeySocket, Refusal> {
        let bin = self
            .hooks
            .key_bin
            .clone()
            .filter(|f| eitri::fs::is_file(b2, f))
            .ok_or_else(|| {
                setup("drgnx-key was not found next to the hub: a keyed job can't get its keys")
            })?;
        let env = self.hooks.shell_env.paths_env();
        let session = match &spec.starter {
            Starter::Session(s) => Some(s.as_str()),
            // a sealed job has no agent session: its key socket goes in the job's dir, as a user job's
            Starter::User | Starter::Sealed(_) => None,
        };
        let path = keys::socket_path(b2, &env, session, dir, id)
            .ok_or_else(|| setup("the job's key socket has no path within a socket's length"))?;
        if let Some(sid) = session {
            runstav::paths::make_session_dir(b2, &env, &runstav::paths::socket_path(b2, &env), sid)
                .map_err(|e| setup(format!("the session's folder: {e}")))?;
        }
        let jk = keys::JobKeys::new(
            id,
            spec.place.keys.clone(),
            self.queue.keys().clone(),
            dir,
            sleipnir::keyline::KEY_WAIT,
        );
        let socket = keys::serve(b2, &path, jk.clone())
            .map_err(|e| setup(format!("the job's key socket {}: {e}", path.display())))?;
        Ok(KeySocket {
            socket: Some(socket),
            keys: jk,
            bin,
        })
    }

    /// Container job ID's keys, answered through its sidecar, and its own copy (in DIR: the container relabels what it
    /// mounts) of the static `drgnx-key` next to the hub.
    fn container_keys(
        &self,
        b2: &saman::Blocking,
        id: &str,
        dir: &Path,
        spec: &ExecSpec,
    ) -> Result<KeySocket, Refusal> {
        let from = self
            .hooks
            .px_dir
            .as_deref()
            .map(|d| d.join(keys::static_key_name(net::podman_arch())))
            .filter(|f| eitri::fs::is_file(b2, f))
            .ok_or_else(|| {
                setup("the static drgnx-key was not found next to the hub: a keyed container job can't get its keys")
            })?;
        let bin = dir.join("drgnx-key");
        // the container runs this copy: its write descriptor kept out of the hub's other forks (hlaup)
        hlaup::copy(b2, &from, &bin)
            .map_err(|e| setup(format!("drgnx-key for the job ({}): {e}", from.display())))?;
        Ok(KeySocket {
            socket: None,
            keys: keys::JobKeys::new(
                id,
                spec.place.keys.clone(),
                self.queue.keys().clone(),
                dir,
                sleipnir::keyline::KEY_WAIT,
            ),
            bin,
        })
    }

    pub(super) async fn launch(
        self: Arc<Self>,
        id: &str,
        dir: &Path,
        spec: ExecSpec,
        permit: Option<queue::Slot>,
    ) -> Result<(), Refusal> {
        let mut permit = permit;
        let launched = self.clone().launch_with(id, dir, spec, &mut permit).await;
        // a launch that failed while it still held its slot ends the job infra, naming why (the slot's drop would end
        // it cancelled, with no cause)
        if let Err(e) = &launched {
            let why = format!("could not start: {}", e.message);
            annall::done(
                self.queue
                    .ended(
                        id,
                        queue::Exited::new(forseti::Verdict::Infra(why), 0.0),
                        now() as u64,
                    )
                    .await,
                "exec",
            );
        }
        launched
    }

    async fn launch_with(
        self: Arc<Self>,
        id: &str,
        dir: &Path,
        mut spec: ExecSpec,
        permit: &mut Option<queue::Slot>,
    ) -> Result<(), Refusal> {
        // a suite whose rows a runner may split runs here whole
        spec.argv = local_argv(&spec.argv, spec.place.suite.as_ref());
        let name = self.hooks.systemd.then(|| unit::unit_name(id));
        let mut relay = None;
        // a keyed command job asks the hub for its keys on a socket of its own, through drgnx-key in front of it; a
        // keyed container job asks its sidecar, through its copy of drgnx-key as the entrypoint
        let keyed = if spec.place.keys.is_empty() {
            None
        } else if spec.container.is_some() {
            // the copy of drgnx-key is made on a blocking thread of the runtime, as the key socket below is
            let (me, job, at, of) = (self.clone(), id.to_owned(), dir.to_owned(), spec.clone());
            let k = crate::clock::blocking(move |b| me.container_keys(b, &job, &at, &of))
                .await
                .map_err(|e| setup(format!("the job's keys: {e}")))??;
            Some(k)
        } else {
            // the socket is bound on a blocking thread of the runtime (its answering task starts there)
            let (me, job, at, of) = (self.clone(), id.to_owned(), dir.to_owned(), spec.clone());
            let k = crate::clock::blocking(move |b| me.key_socket(b, &job, &at, &of))
                .await
                .map_err(|e| setup(format!("the job's key socket: {e}")))??;
            spec.argv = keys::wrapped_argv(&k.bin, &spec.place.keys, &spec.argv);
            Some(k)
        };
        let key_env = keyed.as_ref().and_then(|k| k.socket.as_ref()).map(|s| {
            (
                "DRGNX_KEY_SOCK".to_string(),
                s.path().to_string_lossy().into_owned(),
            )
        });
        let (inner, status) = match &spec.starter {
            _ if spec.container.is_some() => {
                let (s, r) = self.container_spec(id, dir, &spec, keyed.as_ref()).await?;
                relay = r;
                (s, None)
            }
            // the conformance lane has no sandbox for a job: its jobs run as the user's do
            Starter::Session(_) | Starter::Sealed(_) if unsandboxed_for_tests(&self.hooks) => (
                plain_spec(&spec, agent_plain_env(&self.hooks.shell_env)),
                None,
            ),
            // a sealed job's label keys its sandbox's folders as a session's id does
            Starter::Session(sid) | Starter::Sealed(sid) => {
                let worktree = spec
                    .worktree
                    .clone()
                    .ok_or_else(|| refusal("a session's job needs its worktree"))?;
                // the lock's protected files stay read-only for a job as for the session itself
                // the variables the start named (a sealed rerun's test selector; a session's job names none),
                // then the key socket's, last, so a named variable never redirects it
                let mut env = tool_env(&self.hooks.shell_env);
                env.extend(spec.user.env.iter().cloned());
                env.extend(key_env.clone());
                let plan = LaunchPlan {
                    argv: spec.argv.iter().map(OsString::from).collect(),
                    env,
                    session_meta: None,
                    protected_ro: crate::agents::lock::PROTECTED_RO
                        .iter()
                        .map(|p| worktree.join(p))
                        .collect(),
                    login_dir: None,
                    enforced: Enforced::Yes,
                    gateway: false,
                    trace: None,
                    ro_files: Vec::new(),
                    gateway_url_env: Vec::new(),
                    secrets_bus: false,
                    starts_apart: false,
                    own_home: None,
                };
                // the protected files the launch makes empty to pin them go at the job's end (`finish`), before its
                // tree's key is read again: they were never the agent's
                let (list, tree, ro) =
                    (dir.join(STUBS), worktree.clone(), plan.protected_ro.clone());
                crate::clock::blocking(move |b| crate::sandbox::note_missing(b, &list, &tree, &ro))
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map_err(|e| e.to_string()))
                    .map_err(|e| setup(format!("the job's stub list: {e}")))?;
                // a keyed job reads drgnx-key (the file alone) and reaches its key socket (the path alone)
                let shape = SessionShape {
                    sid: sid.clone(),
                    cwd: spec.cwd.clone(),
                    write: vec![worktree],
                    read: keyed.iter().map(|k| k.bin.clone()).collect(),
                    net: NetCell::ProviderAndPackages,
                    sockets: keyed
                        .iter()
                        .filter_map(|k| k.socket.as_ref())
                        .map(|s| s.path().to_path_buf())
                        .collect(),
                    browser: None,
                    resume: None,
                    view: None,
                };
                let l = launch::launch(&self.hooks.shell_env.paths_env(), &plan, &shape).await?;
                (l.spec, l.status)
            }
            Starter::User => (
                plain_spec(
                    &spec,
                    user_env(self.hooks.shell_env.vars_os(), &(self.hooks.key_envs)()),
                ),
                None,
            ),
        };
        let mut inner = inner;
        for (k, v) in &spec.user.env {
            inner.env.retain(|(n, _)| n != k.as_str());
            inner.env.push((k.into(), v.into()));
        }
        // a sandboxed session's job got it in its plan; the others' environment is this one
        if status.is_none()
            && let Some((k, v)) = &key_env
        {
            inner.env.push((k.into(), v.into()));
        }
        let memory = spec
            .user
            .memory_max
            .as_deref()
            .unwrap_or(self.hooks.memory.as_str());
        // the job's deadline, so a harness can dump its state before its time box ends (design §5.7); a container
        // job's podman passes it in
        if status.is_none()
            && let Some(t) = spec.time_box()
        {
            let deadline = (now() + t.as_secs_f64()).ceil() as u64;
            inner.env.push((
                jord::linux::podman::DEADLINE_ENV.into(),
                deadline.to_string().into(),
            ));
        }
        let wrap = if keyed.is_some() {
            unit::wrap_to_hub
        } else {
            unit::wrap
        };
        // the job's slice holds its scope and its containers: its limit is the job's, whatever runs in it
        let slice = unit::job_slice_name(id);
        #[cfg(target_os = "linux")]
        if name.is_some() {
            let (s, m) = (slice.clone(), memory.to_string());
            let set = crate::clock::blocking(move |b| {
                jord::linux::slices::set(b, &s, &[("MemoryMax", m)])
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r.map_err(|e| e.to_string()));
            if let Err(e) = set {
                tracing::warn!(
                    "job {id}: its slice's memory limit not set ({e}); its scope's holds"
                );
            }
        }
        let wrapped = wrap(
            inner,
            dir,
            name.as_deref().map(|n| unit::Scope {
                name: n,
                memory,
                slice: &slice,
                time_box: spec.time_box(),
            }),
            spec.user.nice,
            &self.hooks.shell_env,
        );
        // a job's process outlives the hub: its group is the job store's (adopted by the next hub, never reaped by it)
        let job_opts = draugr::Opts {
            owner: draugr::groups::Owner::JobStore,
            ..draugr::Opts::default()
        };
        let mut child = match draugr::spawn_pinned_with(wrapped, &job_opts).await {
            Ok(c) => c,
            Err(e) => {
                if let Some(r) = relay {
                    r.end().await;
                }
                return Err(setup(format!("starting the job: {e}")));
            }
        };
        let pid = child.id();
        // a keyed job's output reaches its log only through the hub's redactor
        let keyed = keyed.map(|k| {
            let out = child.take_stdout().expect("the job's stdout");
            let log = dir.join("log");
            let (queue, job) = (self.queue.clone(), id.to_string());
            let told = log.clone();
            let pump = crate::clock::spawn(
                "exec:key-log",
                keys::pump(out, log, k.keys.redactor(), move |b, to| {
                    queue
                        .feed()
                        .wrote(b, &job, 1, &told, to, crate::runners::link::wall_ms())
                }),
            );
            Keyed {
                socket: k.socket,
                pump,
            }
        });
        let read = saman::blocking::FS
            .run("leidangr-start-time", move |b| draugr::start_time(b, pid))
            .await
            .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
        let start_time = match start_time_or_refuse(read, pid) {
            Ok(t) => t,
            Err(e) => {
                let _group_ended =
                    draugr::kill_group(pid, Duration::from_secs(1), &draugr::RealSignaller).await;
                return Err(e);
            }
        };
        // the boot it starts in: a restarted hub's job store takes a process of another boot as gone (none read: the same)
        let boot_id = saman::blocking::FS
            .run("leidangr-boot-id", draugr::boot_id)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let started = now();
        let mut meta = Meta {
            id: id.to_string(),
            session: spec.starter.session(),
            kind: spec.kind.name().to_string(),
            argv: spec.argv.clone(),
            cwd: spec.cwd.display().to_string(),
            started,
            timebox_s: spec.time_box().map(|t| t.as_secs_f64().ceil() as u64),
            deadline: spec.time_box().map(|t| started + t.as_secs_f64()),
            unit: name,
            pid: Some(pid),
            start_time: Some(start_time),
            entity: None,
            image: spec.container.as_ref().map(|c| c.image.clone()),
            name: spec.user.name.clone(),
            relay: relay.as_ref().map(|r| r.sidecar_name().to_string()),
            keyed: keyed.is_some(),
        };
        // the process is the job store's from here: a hub that restarts finds it there, and stops it by it
        let mut proc = crate::runners::job::Proc {
            pid,
            start_time,
            // the job's process leads its own group (draugr's spawn)
            pgid: pid,
            boot_id,
            unit: meta.unit.clone(),
            relay: meta.relay.clone(),
            keyed: meta.keyed,
            entity: None,
            at: started,
        };
        // a networked job's relay answers for as long as the job runs; a graceful hub stop ends it through `nets`. It is
        // there before the job store shows the launch (the sidecar named in the job's meta): a stop that finds the sidecar
        // named finds its stop handle too
        let relay = relay.map(|net| {
            let (tx, stop) = tokio::sync::oneshot::channel();
            saman::lock(&self.nets).insert(id.to_string(), tx);
            Net { net, stop }
        });
        // a test looks at the table of stop handles here, before the job store is asked for the launch: the handle is
        // there, whatever the order of a stop and the launch afterwards
        #[cfg(any(test, feature = "test-support"))]
        if let Some(h) = &self.hooks.doubles.launched_hold {
            h(id).await;
        }
        // beside the record: until its wrapper has the word, the folder says that nothing of the job ran
        let held = (dir.to_path_buf(), unit::token(pid, start_time));
        let written = saman::blocking::FS
            .run("leidangr-hold", move |b| unit::hold(b, &held.0, &held.1))
            .await;
        if !matches!(written, Ok(Ok(()))) {
            tracing::warn!("job {id}: a restart takes it as one that ran: {written:?}");
        }
        #[cfg(feature = "test-hooks")]
        launch_held("before-record").await;
        if let Err(e) = self.queue.launched(id, proc.clone()).await {
            saman::lock(&self.nets).remove(id);
            let _group_ended =
                draugr::kill_group(pid, Duration::from_secs(1), &draugr::RealSignaller).await;
            return Err(setup(format!(
                "the job's process is not kept: {}",
                e.message()
            )));
        }
        // the store holds the process: the command starts now, and never before. A wrapper that is gone already (a stop
        // came first) is the watch's to record
        #[cfg(feature = "test-hooks")]
        launch_held("after-record").await;
        if let Err(e) = unit::go(&mut child, &unit::token(pid, start_time)).await {
            tracing::info!("job {id}: its wrapper ended before its command: {e}");
        }
        // The sandbox helper reports on a pipe; a launch whose status is not read hangs (Task 10).
        if let Some(fd) = status {
            let log = dir.join("log");
            let read = crate::clock::blocking(move |b| {
                gleipnir::read_status(
                    fd,
                    &|_| {
                        eitri::fs::read_to_string(b, &log)
                            .map(|t| t.lines().next().unwrap_or("").to_string())
                            .unwrap_or_default()
                    },
                    Duration::from_secs(20),
                )
            })
            .await
            .map_err(|e| setup(format!("reading the sandbox status: {e}")))?;
            if let Err(e) = read {
                let _group_ended =
                    draugr::kill_group(pid, Duration::from_secs(1), &draugr::RealSignaller).await;
                return Err(e);
            }
        }
        meta.entity = self.record_start(&meta).await;
        if meta.entity.is_some() {
            proc.entity = meta.entity.clone();
            if let Err(e) = self.queue.launched(id, proc).await {
                tracing::warn!("job {id}: its graph entity is not kept: {}", e.message());
            }
        }
        let me = self.clone();
        let id = id.to_string();
        self.watch_progress(&id, &spec.argv);
        let guard = guard_of(&spec);
        // the room is the process's now: released at its exit, never by a hub that stops while it runs (the next
        // hub's restart adopts it, or ends it when it is gone)
        let held = match permit.take() {
            Some(slot) => {
                slot.to_process();
                true
            }
            None => false,
        };
        self.tasks.spawn("exec:watch", async move {
            // a real wait (the child's end): a test's barrier waits for a job that ends, and names one that does not;
            // an advance does not wait for it (the job's time box may be what ends it)
            crate::clock::real_long(me.clone().watch(&id, Some(child), relay, keyed, guard)).await;
            if held {
                annall::done(me.queue.release(&id).await, "exec");
            }
            me.pump();
        });
        Ok(())
    }

    /// Job ID's progress file, when ARGV names one and an editor listens: looked at every [`progress::EVERY`] while
    /// the job runs (its end looks once more, before `exec-done`).
    fn watch_progress(self: &Arc<Self>, id: &str, argv: &[String]) {
        let Some(file) = progress::file_of(argv) else {
            return;
        };
        if self.hooks.events.is_none() {
            return;
        }
        saman::lock(&self.progress).insert(id.to_owned(), (file, progress::Watch::default()));
        let me = self.clone();
        let id = id.to_owned();
        self.tasks.spawn("exec:progress", async move {
            // a job's progress file is another program's: nothing announces a write to it
            let mut due = stund::Schedule::every("a job's progress file", progress::EVERY);
            while matches!(me.end(&id).await, Ok(None)) && me.look_progress(&id, false).await {
                due.next().await;
            }
            // a job that left the table without its end (lost) takes its watch with it
            saman::lock(&me.progress).remove(&id);
        });
    }

    /// One look at job ID's progress: what changed goes to the editors as `exec-progress`. LAST: the job ended, its
    /// watch goes. False when the job has no watch (any more).
    pub(super) async fn look_progress(&self, id: &str, last: bool) -> bool {
        let Some(file) = saman::lock(&self.progress)
            .get(id)
            .map(|(file, _)| file.clone())
        else {
            return false;
        };
        let plan = progress::plan_of(&file);
        let (step, plan) = saman::blocking::FS
            .run("leidangr-progress-read", move |b| {
                (progress::read(b, &file), progress::read(b, &plan))
            })
            .await
            .unwrap_or((None, None));
        let mut all = saman::lock(&self.progress);
        let Some((file, watch)) = all.get_mut(id) else {
            return false;
        };
        let mut events = watch.look(id, step, plan);
        for e in &mut events {
            e["file"] = json!(file.display().to_string());
        }
        if last {
            all.remove(id);
        }
        drop(all);
        if let Some(ed) = &self.hooks.events {
            for e in events {
                ed.broadcast("exec-progress", e);
            }
        }
        !last
    }
}

/// `DRGNX_TEST_LAUNCH_HELD` (test-hooks): a launch stops for good at POINT while a file of that name is in the folder
/// that the variable names, and takes the file with it, so a test kills this process at exactly that point.
#[cfg(feature = "test-hooks")]
async fn launch_held(point: &str) {
    let Some(dir) = stig::var_os("DRGNX_TEST_LAUNCH_HELD") else {
        return;
    };
    let file = std::path::Path::new(&dir).join(point);
    if eitri::fs::remove_file_async(file).await.is_ok() {
        std::future::pending::<()>().await;
    }
}
