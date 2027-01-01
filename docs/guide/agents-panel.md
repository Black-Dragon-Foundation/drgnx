# The Agents panel

The Agents panel is on the right of the window. It shows the agents of the open project: what each one does, what it waits
for, and its questions to you. Press `Ctrl L` (command `agent.focus`) to go to it. This page names the VS Code keys; with [the Emacs
keys](typing.md#turn-on-the-emacs-keys), `C-c a` goes to the panel, `C-c n` starts an agent, `C-c k` stops it, `C-RET` allows
and `C-g` closes or denies. All windows of a project show the same
agents. Each window has its own selection.

**Show or hide the agents panel** (command `agent.toggle`, `Ctrl Alt B`; with the Emacs keys `C-c B`) hides the panel
or shows it again. The x in its head and the button at the right of the status bar do the same. The agents go on while
the panel is hidden, and what you typed there stays. The button says how many agents wait for an answer. A hidden panel
stays hidden after a restart, in each window on its own.

In a narrow window the panel is a strip with one button. The number on the button says how many agents need you. The
button and `Ctrl L` open the panel over the file. `Esc`, or a click beside the panel, closes it, and the keys go back to
where they were.

## The list

Each row has a dot, the sign and the name of the agent, what it does now, and how long it has been so. The sign of the second
Claude is `C2`, that of the third one `C3`. In a narrow window the cross at the top of the panel closes it too.

| Dot | Meaning |
|---|---|
| orange | It needs you: it asks a question, or its budget is used up |
| blue, with a halo | It works |
| green | It is done, or ready |
| grey | It starts, or it waits for something |
| ring | You stopped it, you took over, it ended, or it runs in a terminal and drgnx does not see it at work |
| red | It failed |

The agents that need you are first. Then come those that run, wait, are done, are stopped, failed and ended. In each of
these the newest change is first. The selected agent stays selected when the order changes.

With more than 10 agents (setting `agents.panel.group-after`) the list has groups. "Need you" is always open. Click
another heading, or press `Enter` on it, to open or close the group.

When an agent of another project needs you, a line at the foot names the project, and says how many more projects have
such an agent. "Show" opens the one that it names and selects the first of them that needs you. Its question takes the
keys only when you did not put them somewhere else in the meantime. Cancel the open, or open another project, and no
agent is selected. When no window shows the panel, a notice says that an agent needs you.

## Start an agent

Click the plus at the top of the list, or press `Ctrl Shift A` (command `agent.new`). The panel shows "New agent":

1. Choose the agent. The list has Claude, Codex, Antigravity, Kimi, opencode, DeepSeek, the ones that run through
   OpenRouter or Ollama, and each profile of your own. You need no file of settings for them. An entry says "not
   installed" or "no key" when it cannot start, and the line under the field says why. The agent that is chosen at first
   is one that can start.
2. Choose the folder. A project with linked worktrees has one line for each of them.
3. Write what the agent must do first, and press `Ctrl Enter` or "Start". `Enter` makes a new line.

drgnx keeps the agent and the folder that you used last in the project, and the text that you did not send. While the agent
starts, a second press starts no second agent. When it is ready, its conversation opens, unless you went on to something
else.

When the start fails, your message stays in the field, and the panel shows the last words of the agent. If they are about a
sign-in, "How to sign in" opens the guide's page about it. When the connection ends during the start, drgnx asks the hub
again when it is back, and one agent starts, not two.

`Esc` goes back to the list.

## When an agent cannot start

drgnx installs no agent and signs in to none. Claude Code and Codex need a second program, which drgnx talks to them
with: `claude-agent-acp` and `codex-acp`. When the agent is on your machine and that program is not, "New agent" says so
and names the program. When "New agent" says that an agent is not on this machine, it names the program that it starts.
Install that program as its maker says, on the `PATH` of your login shell, or give the profile the
full path of the program.

drgnx reads the `PATH` of your login shell itself, when the hub starts and each time you open "New agent". It does not
wait for the read. A program that you install later is found with no restart. The shell is read in your home folder: a
tool that `mise` or `asdf` sets for your whole account is found, and one that only a project's folder sets is not. When
your login shell cannot be read, "New agent" says why. drgnx takes only the `PATH` from that shell and no other
variable.

An agent that needs a provider's key says "drgnx has no key for" and the provider. drgnx cannot take a key from you in
the editor yet, so choose an agent that signs in by itself.

When the agent says that
you are not signed in, start the program of the agent in a terminal, sign in there, and start the agent here again.

These pages say more: [Claude Code](claude-code.md), [Codex](codex.md), [Kimi Code](kimi.md) and
[Antigravity](antigravity.md). A page that you open from the panel is in a tab of its own, which you can read but not change.

## A chat changes your project

A chat of Claude in your project reads and changes files through drgnx. Its own tools and commands cannot write there.

- It reads a file of the project without a question.
- Before it changes a file, the card names the file and shows the change: a line that goes starts with `−`, a line
  that comes with `+`. **Allow once** makes exactly this change. **Allow in this chat** also allows its later changes of
  files in the project.
- A change of a file that a grant never covers (see below) has the line "drgnx does not write this file for a chat, also
  after a yes." Change such a file yourself, or with an agent in a worktree of its own.
- **Review** and **Undo** show these changes as the work of the chat.

A step that your rules forbid stands in the conversation as "Not allowed: ...", with the rule in words.

## A question of an agent

Select the agent, or run "Go to the next agent that needs you" (`agent.next-needs-you`). The card under the list shows
the command, and the answers that this agent offers.

A command that is longer than the card has a line under it that says how many lines follow. Read them before you allow the
command: click "Show more", turn the wheel, or press `Page Down` while the card has the keys. At the end the line says
"All lines shown".

An agent can send values with its request that the card does not show, for example the description of a command or
the folder that it runs in. Then the card has a line such as "2 more values". Click it to show them below that line,
each with its name, and click it again to hide them. drgnx masks a value that looks like a secret, and shows no value
of a request that names a private file. One yes answers the whole request, also these values.

A request that takes a protection of the agent's program away says so at once: "It asks to run outside its sandbox".
So does a command of Claude with `dangerouslyDisableSandbox`, and a request of Codex for more rights, which the card
shows below that line.

- **Allow once** allows it this time. `Ctrl Enter` does the same.
- **Allow again…** (`Ctrl Shift Enter`) allows nothing yet. It opens a choice in the same card: **In this chat**, which
  is chosen first, or **In this project** ([below](#allow-again-in-this-project)). `Up` and `Down` choose, the button
  says what it does (`Ctrl Enter`), and **Back** or `Esc` closes the choice and denies nothing. No single key gives a
  rule of the project, and a key does nothing for a moment after a card appears or opens.
- **Allow in this chat** also allows the same again in this chat, without a question:
  - for a command, exactly the same command, with the same text;
  - for a change of a file, each later change of files in the project folder of this chat;
  - for another step, exactly the same step.

  It never covers a change of these files, and their card has no **Allow in this chat**:
  - a file under `.git` or `.drgnx`;
  - the agents' own configuration (`.claude`, `.codex`, `.gemini`);
  - a file that starts programs (CI and build files, `Makefile`, `build.rs`, `*.sh`, `.envrc`, `mise.toml`, the
    cargo configuration, toolchain files);
  - a file whose name is that of a secret;
  - a path that leads out of the project folder, also through a link.

  Your rules still apply: a step that they forbid is refused. The conversation says "Allowed in this chat" under each
  step that was allowed this way. It ends when the chat ends.
- **Deny** does not allow it. `Esc` does the same.

### Allow again in this project

A rule of the project answers all chats and agents of the project, also new ones, in the folder of your checkout and in
its worktrees. Before you say yes, the card says what the rule covers: its words, what can change, and where. When
drgnx knows that a command runs code of the project, which agents can change, the card says so before you choose.

- For a command you choose all that the rule covers, or **Only this command**.
- For a change of a file you choose the file, its folder or the folder above. A rule never covers a file that starts
  programs, or a private file.
- When no rule is possible, the row says why ("In this project: not possible"). This is so for the commands that always
  ask, for a command that drgnx cannot read fully, and for an agent with no sandbox.
- When you allowed it in another copy of the project, the card asks again for this copy. When a file that the command
  runs (a `Makefile`, say) changed since your yes, the card says so and asks again.
- The card shows one command that the rule also runs and one that still asks.

The line of a step that a rule allowed ends in "your rule". Open the step to read the rules by name, with **Show the
rule**. A new rule has a notice with **Remove**.

### The list of a project

**Allowed without a question** (in the Agents menu, and in the command palette) shows what agents may do without a
question in the project of the window. Only you can read and change it, in the editor: a program that an agent
started is refused, also in a shell outside its sandbox. drgnx knows such a program by the programs above it, and
it knows an agent that works in a git repository. A program that hides its parent, or one of an agent that works
in no repository, is not caught.

- Each row shows the fixed words of a rule, what can change, and when it was made. A row whose file changed says
  so: the next run asks again.
- A click opens a row: who made it, what it also runs, what still asks, and what it can do. **Change\u{2026}** gives the
  choices of the card: all of these or only this command, or the file or folder. The new rule takes the place of the
  old one.
- **Remove** takes the rule back. The notice has **Undo**, which gives the same rule again, as long as its checkout and
  the files that it runs are as at your yes.
- Write a command in the field to see whether it would run or ask, and which rule answers each part. `git`, `cargo`,
  `go` or `npm` alone is too wide for a rule: the page offers the kinds that you can allow.
- The list counts no uses: drgnx keeps no record that it could count.

A chat asks before it runs a command that is not a plain read. In the permission rules this is the row "run a command"
(`command.run`), which you can set to never or to allow. A plain read is `ls`, `cat`, `head`, `tail`, `wc`, `rg`,
`grep`, `find` or `sed -n` (in a folder that you trusted also `git status`, `diff`, `log`, `show` or `blame`) with only
its common flags. A flag that drgnx does not know makes the command ask.

Some commands always ask in a chat. Their card has **Allow once** and **Deny** only, also when you allowed the same
text before, and also when you set the chat's row for commands or for pushes to allow. A change of one of the files
above asks in the same way when you set the chat's row for file changes to allow. A manager and a worker run with nobody there, so for them
the rules decide alone:

- it sends or publishes something (`git push`, `cargo publish`), or goes to another computer (`ssh`, `curl`, `git
  fetch`);
- it needs administrator rights (`sudo`);
- it installs something (`npm install`, `cargo add`, `npx`);
- it can throw work away (`git reset --hard`, `git checkout`, `rm`, `mv`);
- it runs a text that drgnx does not read (`bash -c`, `python -c`, a pipe into `sh`);
- drgnx cannot read it fully: it has a variable, `$( )`, a redirect to a file or another such form, or the agent does
  not give its text.

Each part of a list of commands counts. A word such as `install` or `push` in any place is enough, so a harmless
command can be on this list too.

A question never takes the keys while you type. The two keys answer only while the card has the keys: after a click in it,
after `F6`, or after "Go to the next agent that needs you". A key that you hold down gives one answer at most, and after an
answer the next question does not get the keys by itself. The same holds for a question that drgnx asks after the hub
answered, such as "End the chat of Claude?": it takes the keys only when they are in the panel, or nowhere. Such a
question names its agent and acts on that one. It goes when the agent ends or goes; "Raise the budget?" also goes when
you select another agent. When you selected another agent before the hub said what runs in a chat, the chat does not
end and a notice says so.

When a question goes, a line says how: you allowed or denied it, the rules denied it, or it ended.

## The conversation

Under the list are the last steps of the selected agent. Click "Conversation", or press `Enter` on the row (command
`agent.open`), to read all of it. The arrow at the top, or `Esc`, goes back to the list.

"Open the conversation in a tab" (`agent.open-tab`) puts it beside your files. You can have more than one side by side, and the
same conversation in the panel and in a tab. A question of the agent is a line in the tab; "Show" goes to its card in the
panel.

- Click a step to see what is inside it: the changed lines, or the output. A long output has "Show more".
- New text does not move what you read. A button says how much is newer, and goes to the end.
- Earlier text comes when you scroll up.
- A step that used a private file says so. Its text is not kept.
- A turn that changed files has a line with "Undo…", and a line over the message field opens the review of all changes: see
  [review and undo an agent's work](review.md).
- When the agent says that you are not signed in, "How to sign in" opens the guide's page about it.
- When the conversation ended, "Go on" under it starts its agent again, with all that was said.

### Copy from a conversation

Drag over the text to select it, also over several messages. A double click selects a word. `Ctrl C` copies the selection,
and `Ctrl A` selects all lines that the panel holds. `Shift` with a click makes the selection longer. The text of a private
file is not in the conversation, so it is not in the copy.

## Write to an agent

The field at the foot writes to the selected agent. `Enter` sends, and `Shift Enter` makes a new line.

- While the agent works, your message waits in the line "Next". The pencil takes it back into the field, and the cross
  takes it away.
- `@file` puts the path of a file into the message. A file on your list of private files is refused.
- What you wrote and did not send stays: when you select another agent, in the other windows, and after a restart. Each agent
  has its own text.
- With the hub away you can write, but not send. When the connection ends while a message is on its way, drgnx sends it
  again when the hub is back, and the agent gets it one time.
- When a conversation is deleted while the field has text, a notice lets you copy the text.

## What you can do with an agent

Click a row with the secondary button, or press `Shift F10` or the Menu key, for [the menu](menus.md). It has only what is
possible now.

| Command | What it does |
|---|---|
| Read the conversation (`Enter`) | Opens the conversation in the panel |
| Stop (`Ctrl Shift Backspace`) | Stops what the agent does now. The chat stays |
| Take over | The agent stops after its step, and you work in its folder |
| Give it back | The agent goes on, and gets your changes first |
| Start again | Starts the program of the agent again, with the same chat, also after its end |
| Undo its work… | Opens the card that shows what an undo of all its work does ([review and undo](review.md)) |
| End | Ends the chat. When something still runs in it, you are asked first |
| Remove from the list | Takes an ended agent out of the list. Its conversation stays |

When the program of an agent ends by itself, the panel shows the last lines that it wrote.

## Earlier conversations

"Go on" copies a saved conversation one time and works in the copy. The original stays as it is. The copy is your data
in drgnx's state folder (`hub/agent-files`). A restart of the computer keeps it, and only "Delete" of the conversation
takes it away. The copy has the conversation, the work of its subagents and the saved results of its tools. It does not
have the program's memory notes of the project. When the copy is gone, the original is in this list again, and the session in the panel says so and
starts nothing new in its place.

Before another service reads a conversation, drgnx asks. This is so when the file names another service than the agent
goes to now, for example OpenRouter or Ollama, and when the file names none. It is also so when you changed the
command or the variables of the agent's profile, because then drgnx cannot know who answers. With "Cancel" nothing
starts. When the
program wrote more into the original after the copy, the list has both: the one of drgnx and the original.

The menu with the three dots at the top of the list has "Earlier conversations" (command `agent.earlier`). It shows the
conversations that ended: those of drgnx, also when their agent is not in the list any more, and those of Claude Code and
Codex. The newest is first. Write in the field to search their text.

- Click one, or press `Enter` on it, to read it. "Go on" starts its agent again with all that was said. A conversation of
  another project goes on in its own folder, and a notice names the folder.
- "Delete…" in its menu (`Shift F10`, or the secondary button) deletes one. drgnx asks first. A conversation
  of Claude Code or Codex is theirs: drgnx can read it, and does not delete it.
- "Delete all…" in the menu at the top asks first too, and says the number: of all projects, and of this one.
  When the number changed in the meantime, nothing is deleted and you are asked again.

drgnx deletes no conversation by itself. An agent cannot open or delete an earlier conversation.

## When a budget is used up

The agent waits, and a note names the budget. "Raise the budget…" asks first: it says the limit and how much is used, and
the button raises the limit to two times its value. If the limit changed in the meantime, nothing is raised and you are
told.

When drgnx does not know which limit was reached, the note has no button.

## When the hub is away

The list stays, with the times at which it was true, and you can do nothing with the agents. "Start the hub" connects
again. Agents that run in the hub's jobs go on.

## An agent of another program

A session of Claude Code that runs in a terminal is in the list, with the title of its conversation. Its dot is blue
while it works and grey while it waits for you there. Another agent that you start in a terminal comes into the list after
`drgnx agents setup` (see [Your agent's tools](agents.md)). drgnx cannot stop either. With `agents.history` off, drgnx
reads none of these.

Click the row, or press `Enter` on it, for its page: whose program it is, its folder, and since when it is connected.
drgnx cannot show its conversation or write to it. "New agent in this folder" opens the form of an agent of drgnx's own
with that folder. `Esc` goes back to the list.
