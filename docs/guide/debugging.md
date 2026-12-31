# Debugging

Run and Debug is a view of the left dock. Press `Ctrl+Shift+D` to show it.

## Start a session

The view lists the run configurations of the project: those of `launch.json`, your own (the setting
`debug.configurations`) and the defaults for the language of the file. Press one to start it. A configuration that
needs the trust of the folder or an input does not start yet; trust the folder with `drgnx trust`.

## In a stop

The file opens at the stopped line. The view shows:

| Section | What it shows | A press on a row |
|---|---|---|
| Variables | each scope with its variables | opens or closes the variable |
| Watch | your expressions and their values | |
| Call Stack | the frames of the stopped thread | selects the frame and opens its line |
| Breakpoints | each breakpoint of the project | opens its file and line |
| Console | the output of the program and your evaluations | |

Type an expression in "Add a watch expression" or in "Evaluate" and press Enter.

## Keys

| Key | What it does |
|---|---|
| `F9` | set or remove a breakpoint on the caret's line |
| `F5` | continue |
| `F10` | step over |
| `F11` | step into |
| `Shift+F11` | step out |
| `Shift+F5` | stop |
