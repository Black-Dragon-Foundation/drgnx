# Debugging

Run and Debug is a view of the left dock. Press `Ctrl+Shift+D` (`C-x C-a C-v` in Emacs keys) to show it.

## Set a breakpoint

Press `F9` on a line, or right-click its line number and choose "Set a breakpoint here". The row is there in a file
whose language has a debugger.

The column of breakpoints is left of the line numbers. It shows in all files of the project while the project has a
breakpoint or a debug session, and a press on it sets or removes a breakpoint. It goes when the last breakpoint is
removed and no session runs.

A breakpoint stays on its line when you type above it. The hub learns the new line when you save the file.

## Start a session

The view lists the run configurations of the project: those of `launch.json`, your own (the setting
`debug.configurations`) and the defaults for the language of the file. Press one to start it.

A task of a start, and a program that asks for a terminal, run in a terminal tab.

`Ctrl+F5` (`C-x C-a C-x` in Emacs keys) starts without debugging: the breakpoints do not stop the program. The
button at the top of the view opens `.vscode/launch.json`, and makes it when there is none. While a session runs,
"Start another" holds the configurations. With two sessions or more, the section Sessions says which one the view and
the buttons are of; a press picks another, until the next stop.

A configuration whose adapter is not installed says what it needs. Where drgnx can install the adapter, the row has a
button for it.

A start can ask first. The view shows the question:

- Trust: a configuration runs programs of the folder. Press `Trust the folder` to allow this and to start.
- An input of the configuration: type the answer and press Enter, or press one of the choices.
- A process to attach to: press it in the list.

A password shows a dot for each character. It is not copied, not undone, not kept and not shown to an agent, a screen
reader or the input method, and "Start" is off while the field is empty. A password that you typed and did not send
is gone when a configuration starts again.

## In a stop

The file opens at the stopped line. The title row shows Paused, and the status bar says the session and why it
stopped; a press on either shows the view. While a session runs, its buttons are on a row under the title of the view:
continue or pause, the three steps, restart and stop.

A program that was attached to has Disconnect, which leaves it running, and a Stop that ends it. A stopped Python
program has Hot reload: it takes the saved functions of the file of the caret.

A button that the adapter refuses says why in the view, or in a notice when the view does not show. An adapter has
10 seconds for a step, a pause or a continue, and 60 seconds to start. Stop does not wait for the adapter: it ends
the session also when the adapter does not answer.

### Values in the text

The lines of the function, up to the stopped line, show in grey at their ends the values of the variables that they
name; a word in a comment or a string does not count. Each variable shows one time, at the nearest such line. The values are those of the frame that is selected in the
Call Stack. They are no part of the file: a copy, a search and a save do not have them. The setting
`debug.inline-values` turns them off.

### The view

The view shows:

| Section | What it shows | A press on a row |
|---|---|---|
| Variables | each scope with its variables | opens or closes the variable |
| Watch | your expressions and their values | |
| Call Stack | the frames of the stopped thread; with more than one thread, each thread, and the frames under the shown one | selects the frame and opens its line; on a thread, shows its frames and variables, and the steps then move that thread |
| Breakpoints | the exception filters of a running session, the data breakpoints, the function breakpoints and each breakpoint of the project | turns a filter on or off, or (the pencil, where the adapter takes one) types its condition; opens a breakpoint's file and line |
| Console | the output of the program and your evaluations | |

Type an expression in "Add a watch expression" or in "Evaluate" and press Enter. Type a function's name in "Break on a
function" to stop where it is called.

The pencil of a breakpoint sets its condition, its hit count and its log message. A log message makes it print and
not stop. The same three are in the menu of a line number, with Disable and Enable; on a line with no breakpoint the
menu adds a conditional breakpoint or a logpoint. The dot of a row turns its breakpoint off and on. The buttons on
the head of Breakpoints turn all of them off or on, and remove all. In a session, the eye on a variable stops the
program when the value changes, where the adapter can; such a breakpoint lasts as long as the session.

Where the adapter gives them, a variable has a button that reads its memory, and a frame has a button that shows its
machine code. Both open a tab with one screen of lines; its arrows show the screen before and after.

## A part of a line

A breakpoint can stand before one call of a line. `Shift+F9` sets or removes one at the cursor, with or without a
session. While the program is stopped, a line with a breakpoint shows a ring at each other place that the adapter can
stop at, when it names two places or more; a click on a ring sets one, a click on a dot removes it. A filled dot is
on, a ring in red is off, and a grey dot was not taken. The dots are no part of the text: not in a copy, a search or a
save, and the cursor goes over one in a step. The list says the line and the column, and the word there.

## Probes and what an agent found

A probe records the value of a name each time its line runs and does not stop there. Put the cursor on the name and
run "Debug: probe the name at the cursor". The Probes list says each name, how often it was hit in the run that is
recorded, and the last values as bars when they are numbers. The ring in the column shows its line.

While an agent looks into a fault through the debugger, the Investigation list says what it supposes, what it
confirmed and what it ruled out. When a change of the agent passed its run, its row opens the text that each file
would have. The list holds what came while the editor ran.

## Objects and recorded runs

The graph button of a scope or of a local opens a tab with the objects that it reaches, as cards with lines between
them. A new object has the word "new", a changed field has a tint, and an object that is gone stands pale once. The
arrow keys go to the next card, `Tab` to the next field of the chosen card, and `Enter` to the object of that field;
a click on a field does the same. Scrolling moves the cards. The graph follows each stop. The button "List or cards"
shows the same objects as lines of text, as a narrow tab always does; there a `+` marks a new object and a `*` a
changed one. Where the walk stopped at its limit, the page says how many objects are not drawn, and "Draw up to 200"
reads again.

With no session, "Recorded Runs" lists the runs of the project. A press shows the stops of a run; a press on a stop
shows its call stack and variables as they were. The pin keeps a run.

## The debug console

The output of the program comes in a tab "Debug Console" in a tile below the code; where a terminal tile is, the tab
is beside it. It opens by itself at the first output of a session and never takes the keys; once you close it, that
session does not open it again. `Ctrl+Shift+Y` shows it and gives it the keys. It has the output of the session that
Run and Debug shows. A group opens and closes with a click, `Right` and `Left`; a closed one says how many lines it
holds. The clock shows the time of each line; in a narrow tile without the milliseconds. A line of a logpoint has its
place at the end, which opens it. While the program is stopped, the field "Evaluate" is under the lines.

## Filter the view

The magnifier in the title of Run and Debug, or `Ctrl+F` while the view has the keys, opens a field. It narrows the
rows that are loaded to those whose name, value, condition or console line holds the word; large and small letters are
the same. A row stays with all that it is in, a closed one that holds a hit shows open, and the number counts the rows
with the word. `Down` goes to the first row. `Esc` takes the filter away, and what you had open stays as it was.

## Wait for another breakpoint

The pencil of a breakpoint has "Waits for" as its last field. A breakpoint that waits stops only after the program
stopped at the other one. Its glyph is a red dot with the hands of a clock, and its row says "after main.rs 12", then
"after main.rs 12, ready". The list leaves out each breakpoint that waits for this one, also over others, so no ring
comes. When the other one is removed, it is a plain breakpoint again.

## The gutter

A file whose language has a debugger has a column left of the line numbers, also before its first breakpoint. The
mouse shows a pale dot where a click sets a breakpoint, and a second click removes it. `F9` does the same at the
caret. Another file has the column only where a program stands in it.

| Mark | What it says |
|---|---|
| red dot | a breakpoint |
| grey dot | the program that runs has not taken it |
| red ring | disabled |
| red dot with two bars | it has a condition or a hit count |
| red diamond | a logpoint: it prints and does not stop |
| amber arrow and band | the program is stopped on this line |
| green outline and band | the line of the caller that you picked |
| red arrow and band | the program stopped on an exception; the line says its type and message at its end, and Run and Debug says them over the variables |

**Values.** The menu of a variable's row changes its value, copies it or its expression, watches it, and writes bytes
where it is in memory (a write that you typed before the program went on is not sent). The menu of a watch changes it
and moves it up or down; a watched value with fields opens. A
value that the stop before had differently is in the warn colour. A long list says **Show more**, a deep stack **Show
more frames**, and two or more library frames in a row are one row that opens them. **Debug: show the value at the
cursor** puts the value of the selection or the name there in a card; **Debug: evaluate the selection** and **Debug:
watch the selection** take the selected text. While the program is stopped, the mouse at rest on a name shows its value
in the same card; a key or a press closes the card. A frame whose code is no file opens its source in a page.

## Keys

| VS Code | Emacs | What it does |
|---|---|---|
| `F9` | `C-x C-a C-b` | set or remove a breakpoint on the caret's line |
| `F5` | `C-x C-a C-r`, `C-x C-a C-a` | with no session, start the project's first run configuration; in a stop, continue |
| `F10` | `C-x C-a C-n` | step over |
| `F11` | `C-x C-a C-s` | step into |
| `Shift+F11` | `C-x C-a C-f` | step out |
| `Shift+F5` | `C-x C-a C-q` | stop |
| `Ctrl+Shift+F5` | `C-x C-a r` | start the session again |
| `Ctrl+F10` | `C-x C-a C-u` | run to the line of the caret |
| | `C-x C-a C-z` | pause |
