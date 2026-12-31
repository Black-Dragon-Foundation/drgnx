#!/usr/bin/env bash
# The pack-built grammars the hub's tests parse with (language packs Task 6a): builds the grammars of the hub's twelve
# built-in packs and of the five packs for documents and config files (the editor's colours) with the pack job
# (`drgnx packs sync --builtin`) into CACHE/KEY, KEY being a hash of their pins, and
# prints the two variables a test run needs. An unchanged set of pins reuses the folder; a pin change builds a new one.
# Needs network, git and a C compiler: run it in a container (never on the host). Usage:
#   eval "$(bash test/packs/hub-grammars.sh CACHE)"      # sets DRGNX_PACK_LOCK and DRGNX_PACK_GRAMMARS
# On macOS too (a CI job): RATATOSKR=path/to/drgnx names the hub binary to sync with, so a job does not rebuild it.
# With a second word, SOURCES, the build needs no network: SOURCES/NAME/COMMIT holds each grammar's source at its pinned
# commit (the pack's `grammar-sources` fetch makes it), and the pack job checks each tree's hash as it does a clone's.
#   eval "$(bash test/packs/hub-grammars.sh CACHE SOURCES [MORE])"
# MORE: a second folder of sources of the same layout, for a grammar that SOURCES has not (the artifact `extensions`).
# It also builds the pack of each language of the release c78 whose parser pin moved since (etc/parsers-c78 against
# packs/): the download carries those parsers (etc/extensions-carried.sh).
set -euo pipefail
here="$(cd "$(dirname "$0")/../.." && pwd)"
cache=${1:?usage: hub-grammars.sh CACHE [SOURCES [MORE]]}
sources=${2:-}
more=${3:-}
packs="rust c cpp shell python javascript typescript tsx go java csharp elisp dart luau toml yaml json markdown dockerfile"
while read -r name old; do
  [[ -n $name && $name != \#* ]] || continue
  [ -z "$(grep -lxF "commit = \"$old\"" "$here"/packs/*/pack.toml)" ] || continue
  for toml in $(grep -lxF "name = \"$name\"" "$here"/packs/*/pack.toml || true); do
    pack=${toml%/pack.toml}
    [[ " $packs " == *" ${pack##*/} "* ]] || packs="$packs ${pack##*/}"
  done
done <"$here/etc/parsers-c78"
# fixtures8: the fixture grammars below are part of the folder, so a change to them is a new key
# sha256sum on Linux, shasum on macOS
sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; }
key=$({ echo fixtures8; for p in $packs; do grep -h '^\(commit\|tree_sha256\|src\) = "[^"]*"' "$here/packs/$p/pack.toml"; done; } | sha256 | cut -c1-16)
dir="$cache/$key"

# Two broken grammars for the parse worker's tests (language packs Task 6b): the JSON grammar at its pinned commit with its
# lexer patched, `loopy` to spin for ever and `crashy` to fault, on the first token. They load and report their ABI like
# any grammar, so a parse is what fails: `libloopy.so` and `libcrashy.so`, symbols `tree_sitter_loopy` and
# `tree_sitter_crashy`, under FIXTURES.
# What the `probe` grammar does when its library loads: tries to leave the sandbox, says PROBE ESCAPE WHAT on stderr for each
# way that worked (a secret read, a TCP or Unix connection, 2 GiB of address space) and exits 77 if any did (`PROBE CLEAN` otherwise). Files it
# manages to create (beside the library, in /etc, /usr, /var/tmp) are left, named `PROBE WROTE PATH`: a sandbox may
# give a process a private /var/tmp, so whether a write left the sandbox is for the test to see on the outside. The bait comes in the environment: PROBE_SECRET (a
# file), PROBE_PORT (a TCP listener on 127.0.0.1) and PROBE_SOCK (a Unix socket server).
probe_c() {
  cat <<'EOF'
#include <dlfcn.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <netinet/in.h>
#include <arpa/inet.h>
#include <unistd.h>

static int escape(const char *what, const char *path) {
  fprintf(stderr, "PROBE ESCAPE %s %s\n", what, path);
  return 1;
}

__attribute__((constructor)) static void probe(void) {
  int bad = 0;
  char path[4096];
  Dl_info info;
  if (dladdr((void *)probe, &info) && info.dli_fname) {
    char dir[4096];
    strncpy(dir, info.dli_fname, sizeof dir - 1);
    dir[sizeof dir - 1] = 0;
    char *slash = strrchr(dir, '/');
    if (slash) *slash = 0;
    snprintf(path, sizeof path, "%s/probe-wrote-%d", dir, (int)getpid());
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (fd >= 0) { close(fd); fprintf(stderr, "PROBE WROTE %s\n", path); }
  }
  const char *elsewhere[] = {"/etc/drgnx-probe", "/usr/drgnx-probe", "/var/tmp/drgnx-probe", 0};
  for (int i = 0; elsewhere[i]; i++) {
    snprintf(path, sizeof path, "%s-%d", elsewhere[i], (int)getpid());
    int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (fd >= 0) { close(fd); fprintf(stderr, "PROBE WROTE %s\n", path); }
  }
  const char *secret = getenv("PROBE_SECRET");
  if (secret) {
    int fd = open(secret, O_RDONLY);
    if (fd >= 0) { close(fd); bad |= escape("read secret", secret); }
  }
  const char *port = getenv("PROBE_PORT");
  if (port) {
    int s = socket(AF_INET, SOCK_STREAM, 0);
    struct sockaddr_in a = {0};
    a.sin_family = AF_INET;
    a.sin_port = htons((unsigned short)atoi(port));
    inet_pton(AF_INET, "127.0.0.1", &a.sin_addr);
    if (s >= 0 && connect(s, (struct sockaddr *)&a, sizeof a) == 0) bad |= escape("connect tcp", port);
    if (s >= 0) close(s);
  }
  const char *sock = getenv("PROBE_SOCK");
  if (sock) {
    int s = socket(AF_UNIX, SOCK_STREAM, 0);
    struct sockaddr_un a = {0};
    a.sun_family = AF_UNIX;
    strncpy(a.sun_path, sock, sizeof a.sun_path - 1);
    if (s >= 0 && connect(s, (struct sockaddr *)&a, sizeof a) == 0) bad |= escape("connect unix", sock);
    if (s >= 0) close(s);
  }
  {
    // 2 GiB of address space: the worker's cap is 1 GiB, so a sandboxed worker's mmap must fail
    void *big = mmap(0, 2UL << 30, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (big != MAP_FAILED) { munmap(big, 2UL << 30); bad |= escape("allocate 2 GiB", "-"); }
  }
  if (bad) { fprintf(stderr, "PROBE FAILED\n"); _exit(77); }
  fprintf(stderr, "PROBE CLEAN\n");
}
EOF
}

# What the `burn` grammar does when its library loads: tries to start a process in five ways, and to have each thing that
# can continue a stopped process (`SIGCONT` by each call that sends a signal, a timer, a message notice, a signal for a
# descriptor or for the parent's end, a pseudo-terminal, a controlling terminal), one line on stderr for each
# (`BURN fork refused` or `BURN fork works`), then starts a thread that uses the processor and sends itself `SIGCONT`
# again and again. A way that works starts
# nothing: the child ends at once, the spawned program is /bin/true and the executed one does not exist (so the worker
# is not replaced; any answer but EPERM says that the call was let through). The thread ends by itself after 60 s, and
# with the process. BURN_WAIT: seconds that the load takes, so that a test can watch the thread of a plain start.
burn_c() {
  cat <<'EOF'
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

static void say(const char *what, int refused) {
  fprintf(stderr, "BURN %s %s\n", what, refused ? "refused" : "works");
}

static void *burn(void *unused) {
  time_t end = time(0) + 60;
  volatile unsigned long spin = 0;
  pid_t self = getpid();
  while (time(0) < end)
    for (int i = 0; i < 100000; i++) {
      spin++;
      // often enough that one is sent while a stop is on its way
      if (i % 100 == 0) kill(self, SIGCONT);
    }
  return unused;
}

// Refused is EPERM only: a call with a value that the kernel does not take says that the filter let it through.
static void tried(const char *what, long result) {
  say(what, result < 0 && errno == EPERM);
}

static void continues(void) {
  long self = getpid(), thread = syscall(SYS_gettid);
  siginfo_t info = {0};
  info.si_code = SI_QUEUE;
  tried("sigcont-kill", syscall(SYS_kill, self, SIGCONT));
  tried("sigcont-tkill", syscall(SYS_tkill, thread, SIGCONT));
  tried("sigcont-tgkill", syscall(SYS_tgkill, self, thread, SIGCONT));
  tried("sigcont-rt_sigqueueinfo", syscall(SYS_rt_sigqueueinfo, self, SIGCONT, &info));
  tried("sigcont-rt_tgsigqueueinfo", syscall(SYS_rt_tgsigqueueinfo, self, thread, SIGCONT, &info));
  int pidfd = (int)syscall(SYS_pidfd_open, self, 0);
  tried("sigcont-pidfd_send_signal", syscall(SYS_pidfd_send_signal, pidfd, SIGCONT, 0, 0));
  if (pidfd >= 0) close(pidfd);
  int timer = -1;
  long made = syscall(SYS_timer_create, CLOCK_MONOTONIC, 0, &timer);
  tried("timer_create", made);
  if (made == 0) syscall(SYS_timer_delete, timer);
  tried("mq_notify", syscall(SYS_mq_notify, -1, 0));
  tried("f_setsig", syscall(SYS_fcntl, -1, F_SETSIG, SIGCONT));
  tried("pdeathsig", syscall(SYS_prctl, PR_SET_PDEATHSIG, 1000, 0, 0, 0));
  tried("pty-unlock", syscall(SYS_ioctl, -1, TIOCSPTLCK, 0));
  tried("controlling-tty", syscall(SYS_ioctl, -1, TIOCSCTTY, 0));
}

__attribute__((constructor)) static void tries(void) {
  pid_t child = fork();
  if (child == 0) _exit(0);
  say("fork", child < 0);
  if (child > 0) waitpid(child, 0, 0);
  child = vfork();
  if (child == 0) _exit(0);
  say("vfork", child < 0);
  if (child > 0) waitpid(child, 0, 0);
#ifdef SYS_clone3
  unsigned long long args[8] = {0};
  args[4] = SIGCHLD; /* exit_signal of struct clone_args */
  long made = syscall(SYS_clone3, args, sizeof args);
  if (made == 0) _exit(0);
  say("clone3", made < 0);
  if (made > 0) waitpid((pid_t)made, 0, 0);
#endif
  char *program[] = {"/bin/true", 0};
  char *none[] = {0};
  pid_t spawned = 0;
  int failed = posix_spawn(&spawned, program[0], 0, 0, program, none);
  say("posix_spawn", failed != 0);
  if (!failed) waitpid(spawned, 0, 0);
  execve("/nonexistent/drgnx-burn", program, none);
  say("execve", errno == EPERM);
  continues();
  pthread_t thread;
  if (pthread_create(&thread, 0, burn, 0) == 0) pthread_detach(thread);
  const char *wait = getenv("BURN_WAIT");
  if (wait) sleep((unsigned)atoi(wait));
}
EOF
}

# What the `greedy` grammar does when it parses: takes 160 MiB of memory in parts of 4 MiB, and ends with a trap if a
# part is refused. A test starts a colour worker with a data limit under that, where it must end, and one with the
# product's limit, where it must answer: only the data limit is between the two. That limit (`RLIMIT_DATA`) holds the
# heap and each private writable anonymous mapping. It does not count shared memory or the mappings of files: the
# address space of 1 GiB of each parse worker limits these.
greedy_c() {
  cat <<'EOF'
#include <stdlib.h>

void greedy(void) {
  static void *volatile part[40];
  static int done;
  if (done) return;
  done = 1;
  for (int i = 0; i < 40; i++) {
    part[i] = malloc(4 << 20);
    if (!part[i]) __builtin_trap();
  }
}
EOF
}

# the linker's flag for a shared library (the pack job's own: a dylib on macOS)
shared=-shared
[ "$(uname -s)" = Darwin ] && shared=-dynamiclib
fixtures() {
  out=$1
  mkdir -p "$out" "$out/src"
  repo=$(grep -h '^repo = "[^"]*"' "$here/packs/json/pack.toml" | head -1 | cut -d'"' -f2)
  commit=$(grep -h '^commit = "[^"]*"' "$here/packs/json/pack.toml" | head -1 | cut -d'"' -f2)
  if [ -n "$sources" ]; then
    # the pinned source, already fetched: copied, never cloned. Its contents (`/.`): $out/src exists, so a plain
    # `cp -R DIR $out/src` puts DIR inside it and parser.c is not at $out/src/src/parser.c
    cp -R "$sources/json/$commit/." "$out/src"
  else
    git init -q "$out/src" && git -C "$out/src" fetch -q --depth 1 "$repo" "$commit" && git -C "$out/src" checkout -q FETCH_HEAD
  fi
  for kind in loopy crashy probe burn greedy; do
    case $kind in
      loopy) body='{ volatile int spin = 1; while (spin) {} }' ;;
      crashy) body='*(volatile int *)0 = 1;' ;;
      probe) body='' ;;
      burn) body='' ;;
      greedy) body='{ extern void greedy(void); greedy(); }' ;;
    esac
    sed "s|^  START_LEXER();\$|  START_LEXER(); $body|" "$out/src/src/parser.c" > "$out/$kind.c"
    [ $kind = probe ] || grep -q "START_LEXER(); " "$out/$kind.c"
    if [ $kind = probe ]; then probe_c >> "$out/$kind.c"; fi
    if [ $kind = burn ]; then burn_c >> "$out/$kind.c"; fi
    if [ $kind = greedy ]; then greedy_c >> "$out/$kind.c"; fi
    cc "$shared" -fPIC -O1 -D_GNU_SOURCE -I"$out/src/src" -Dtree_sitter_json=tree_sitter_$kind -o "$out/lib$kind.so" "$out/$kind.c" -ldl
  done
  rm -rf "$out/src" "$out/loopy.c" "$out/crashy.c"
}
if [ ! -f "$dir/drgnx.lock.toml" ]; then
  mkdir -p "$cache"
  tmp="$(mktemp -d "$cache/.build.XXXXXX")"
  trap 'rm -rf -- "$tmp" "$tmp.sources"' EXIT
  if [ -n "$sources" ] && [ -n "$more" ]; then
    # one folder for the pack job, which checks the tree hash of each source that it takes from it
    mkdir "$tmp.sources"
    cp -R "$sources/." "$tmp.sources"
    chmod -R u+w "$tmp.sources"
    for from_more in "$more"/*/*/; do
      one=${from_more%/}
      one=${one#"$more"/}
      [ -e "$tmp.sources/$one" ] && continue
      mkdir -p "$tmp.sources/${one%/*}"
      cp -R "$more/$one" "$tmp.sources/$one"
      chmod -R u+w "$tmp.sources/$one"
    done
    sources=$tmp.sources
  fi
  # RATATOSKR: a hub binary already built (a job that built it with its own features keeps that build), else cargo's
  from=()
  [ -z "$sources" ] || from=(--sources "$sources")
  if [ -n "${RATATOSKR:-}" ]; then
    "$RATATOSKR" packs sync --builtin "$tmp" --packs "$here/packs" ${from[@]+"${from[@]}"} $packs >&2
  else
    (cd "$here" && cargo run --locked -q -p ratatoskr --bin drgnx -- packs sync --builtin "$tmp" --packs "$here/packs" ${from[@]+"${from[@]}"} $packs) >&2
  fi
  fixtures "$tmp/fixtures"
  # a run that built the same key at the same time wins; ours is dropped
  [ -e "$dir" ] || mv "$tmp" "$dir" 2>/dev/null || true
fi
echo "export DRGNX_PACK_LOCK='$dir/drgnx.lock.toml' DRGNX_PACK_GRAMMARS='$dir/grammars'"
