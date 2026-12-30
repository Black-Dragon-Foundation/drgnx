# The Agents panel

The Agents panel is on the right of the window. It shows the agents of the open project: what each one does, what it waits
for, and its questions to you. Press `Ctrl L` (command `agent.focus`) to go to it. All windows of a project show the same
agents. Each window has its own selection.

In a narrow window the panel is a strip with one button. The number on the button says how many agents need you. The
button and `Ctrl L` open the panel over the file. `Esc`, or a click beside the panel, closes it, and the keys go back to
where they were.

## The list

Each row has a dot, the sign and the name of the agent, what it does now, and how long it has been so.

| Dot | Meaning |
|---|---|
| orange | It needs you: it asks a question, or its budget is used up |
| blue, with a halo | It works |
| green | It is done, or ready |
| grey | It starts, or it waits for something |
| ring | You stopped it, you took over, it ended, or it runs in its own program |
| red | It failed |

The agents that need you are first. Then come those that run, wait, are done, are stopped, failed and ended. In each of
these the newest change is first. The selected agent stays selected when the order changes.

With more than 10 agents (setting `agents.panel.group-after`) the list has groups. "Need you" is always open. Click
another heading, or press `Enter` on it, to open or close the group.

When an agent of another project needs you, a line at the foot names the project, and says how many more projects have
such an agent. "Show" opens the one that it names. When no window shows the panel, a notice says that an agent needs you.

## A question of an agent

Select the agent, or run "Go to the next agent that needs you" (`agent.next-needs-you`). The card under the list shows
the command, and the answers that this agent offers.

A command that is longer than the card has a line under it that says how many lines follow. Read them before you allow the
command: click "Show more", turn the wheel, or press `Page Down` while the card has the keys. At the end the line says
"All lines shown".

- **Allow once** allows it this time. `Ctrl Enter` does the same.
- **Allow in this chat** also allows the same again in this chat.
- **Deny** does not allow it. `Esc` does the same.

A question never takes the keys while you type. The two keys answer only while the card has the keys: after a click in it,
after `F6`, or after "Go to the next agent that needs you". A key that you hold down gives one answer at most, and after an
answer the next question does not get the keys by itself.

When a question goes, a line says how: you allowed or denied it, the rules denied it, or it ended.

## What you can do with an agent

Click a row with the secondary button, or press `Shift F10` or the Menu key, for [the menu](menus.md). It has only what is
possible now.

| Command | What it does |
|---|---|
| Stop (`Ctrl Shift Backspace`) | Stops what the agent does now. The chat stays |
| Take over | The agent stops after its step, and you work in its folder |
| Give it back | The agent goes on, and gets your changes first |
| Start again | Starts the program of the agent again, with the same chat |
| End | Ends the chat. When something still runs in it, you are asked first |
| Remove from the list | Takes an ended agent out of the list. Its conversation stays |

When the program of an agent ends by itself, the panel shows the last lines that it wrote.

## When a budget is used up

The agent waits, and a note names the budget. "Raise the budget…" asks first: it says the limit and how much is used, and
the button raises the limit to two times its value. If the limit changed in the meantime, nothing is raised and you are
told.

When drgnx does not know which limit was reached, the note has no button.

## When the hub is away

The list stays, with the times at which it was true, and you can do nothing with the agents. "Start the hub" connects
again. Agents that run in the hub's jobs go on.

## An agent of another program

An agent that you start in a terminal comes into the list after `drgnx agents setup` (see [Your agent's
tools](agents.md)). drgnx cannot stop it: its row says that it runs in its own program.
