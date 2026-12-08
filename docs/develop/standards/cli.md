# The command line

**The rule.** One table per program holds its commands, options and argument kinds. `heiti` reads the table to parse
the command line, to print the help, to write the man pages and to write the zsh, bash and fish completion scripts. The
table cannot drift from what the program accepts, because the parser reads it.

**Declaring a command.** A command is a `heiti::Cmd` value, registered at link time next to its handler:

```rust
const ALLOW: heiti::Cmd = heiti::Cmd {
    path: &["jobs", "allow"],
    summary: "Let a project run jobs",
    doc: "Allows a project to run jobs.\n\n- `full`: every job\n- `reduced`: no network",
    examples: &["ratatoskr jobs allow demo --tier full"],
    args: &[heiti::Arg { name: "PROJECT", kind: heiti::Kind::Project, required: true, repeat: false, doc: "the project" }],
    opts: &[heiti::Opt { long: "tier", short: Some('t'), value: Some(heiti::Kind::Choice(&["full", "reduced"])),
        repeat: false, default: Some("full"), doc: "how much" }],
    ..heiti::Cmd::EMPTY
};

fn allow(m: &heiti::Matches) -> villa::Result<std::process::ExitCode> { /* ... */ }

heiti::command!("ratatoskr", ALLOW, allow);
```

- `main` calls `heiti::run(&heiti::Table::linked("ratatoskr")?, args)`. A usage error exits 2 and names the nearest
  command or option. `--help` on any command and `help WORDS` print the help from the table. `heiti` starts no thread and
  no runtime.
- **Rules of the line.** Options go before or after arguments. `--` ends the options. `--opt=value` and `--opt value`
  are the same. An argument of kind `Rest` takes every word after it, untouched (also words that start with `-`): the
  early commands that run before any runtime use it. Two options in one `Group` cannot be given together.
- **Kinds.** `Text`, `Int`, `Choice` need UTF-8. `Path`, `Dir`, `File` and `Rest` keep the exact bytes. `Secret` is
  never completed, never echoed and never in a man page example (the man page shows `VALUE`). `Commit`, `JobId`,
  `Runner`, `Project`, `Plan`, `Task`, `Session`, `Recording`, `Artifact`, `Worktree` and `Machine` are answered by the
  hub when the shell asks for completion: `prog complete KIND PREFIX -- WORDS` prints lines `value<TAB>description`,
  with a backslash, a tab and a newline in a value written as `\\`, `\t` and `\n`. No hub or a slow hub gives the static
  part only.
- **Man pages.** `heiti::man(&table, dir)` writes `prog.1` and one `prog-GROUP.1` for each first word that has
  subcommands. `doc` is a small markdown subset: headings, paragraphs, bullet lists, inline code and code blocks.
- **Completion.** `heiti::script(&table, Shell::Zsh | Bash | Fish)`. The scripts keep a value exact (spaces, quotes,
  `$`), and never start or index a hub.

**Migration.** A program moves group by group. The old parser stays for a group until it moves. A group with no
subcommand gets an explicit one (`jobs` becomes `jobs list`).

**Enforced by:** the conformance test `crates/std/heiti/tests/parse.rs`. The scan rule that refuses argv walking outside
`heiti` comes with the migration of the programs. Owner: `heiti`.

**Why.** `ratatoskr` had about 15,000 lines of hand-written argument parsing, one long usage text, no man page and no
completion. A second list of commands beside the parser always drifts.
