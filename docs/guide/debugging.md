# Debugging

Run and Debug is a view of the left dock. Press `Ctrl+Shift+D` to show it.

## Start a session

The view lists the run configurations of the project: those of `launch.json`, your own (the setting
`debug.configurations`) and the defaults for the language of the file. Press one to start it.

A task of a start, and a program that asks for a terminal, run in a terminal tab.

A configuration whose adapter is not installed says what it needs. Where drgnx can install the adapter, the row has a
button for it.

A start can ask first. The view shows the question:

- Trust: a configuration runs programs of the folder. Press `Trust the folder` to allow this and to start.
- An input of the configuration: type the answer and press Enter, or press one of the choices.
- A process to attach to: press it in the list.

The editor has no hidden field yet, so it does not ask for a password.

## In a stop

The file opens at the stopped line. The view shows:

| Section | What it shows | A press on a row |
|---|---|---|
| Variables | each scope with its variables | opens or closes the variable |
| Watch | your expressions and their values | |
| Call Stack | the frames of the stopped thread | selects the frame and opens its line |
| Breakpoints | the exception filters of a running session, the function breakpoints and each breakpoint of the project | turns a filter on or off; opens a breakpoint's file and line |
| Console | the output of the program and your evaluations | |

Type an expression in "Add a watch expression" or in "Evaluate" and press Enter. Type a function's name in "Break on a
function" to stop where it is called.

The pencil of a breakpoint sets its condition, its hit count and its log message. A log message makes it print and
not stop.

Where the adapter gives them, a variable has a button that reads its memory, and a frame has a button that shows its
machine code. Both open a tab with one screen of lines; its arrows show the screen before and after.

## Objects and recorded runs

The graph button of a scope or of a local opens a tab with the objects that it reaches: each object, its fields and
what they refer to. A `+` marks a new object and a `*` a changed one since the last read.

With no session, "Recorded Runs" lists the runs of the project. A press shows the stops of a run; a press on a stop
shows its call stack and variables as they were. The pin keeps a run.

## Keys

| Key | What it does |
|---|---|
| `F9` | set or remove a breakpoint on the caret's line |
| `F5` | with no session, start the project's first run configuration; in a stop, continue |
| `F10` | step over |
| `F11` | step into |
| `Shift+F11` | step out |
| `Shift+F5` | stop |
