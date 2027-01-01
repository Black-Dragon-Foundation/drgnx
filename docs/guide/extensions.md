# Extensions

When a project has files of languages that are not installed, a strip over the text says how many. **Choose…** shows one question for all of them; **Do not ask for these again** ends it for this project. While they are installed, and when one fails, the status bar says so; a press opens this page.

Run **Extensions** from the command palette. It opens a page in a tab.

- **Installed**, **Updates** and **Available** are the three lists. Type in the search field to keep the names that
  have these letters, or type a file ending (`.scm`) to see what opens such a file. A press on a section's name folds it.
- A press on a language shows its page: its parts, what it can reach, its versions, and if drgnx signed it. Each
  extension has its own repository (those of drgnx are named `drgnx-ext-NAME`); the page shows the address of one
  that is not drgnx's. **Go back** uses the version that is kept on this machine.
- **Add by address** takes the address of a repository. **Look at it** shows the card of what is there: its parts
  and what it can reach. Nothing is looked at while you type, and nothing is installed before **Add**.
- A newer version that asks for more, or for which drgnx does not know it, shows its card first, with what is new
  marked. It is installed only after your yes; **Keep** leaves the version that runs.
- Under **Available**, the part **Not checked by drgnx** names extensions of other people that the signed list
  announces, each with its address. drgnx did not check them. Nothing is fetched before you press **Add…**; then you
  see the card, as with **Add by address**, and nothing is installed before your yes.
- An extension that is not drgnx's builds its parser on your computer, after your yes. That needs a C compiler
  and the closed process (the sandbox) of this computer. The parser stays in a folder of its own, and the editor
  never opens it: it runs in a closed process. Its row says "Colours and definitions come from a closed process." (when that process does not start, it says
"No colours: its closed process does not start."),
  or what is missing. When the download or the build fails, the row says why and has **Try again**. A parser that
  is not built (you stopped the build, or drgnx ended before it was done) is no failure: the row says "not built"
  and has **Build**. An update
  builds the new version first, and the old parser serves until the new one is there. Its page shows under **Parts**
  what its parser does now: **on**, **building**, **failed**, **not built** or **off**.
- The colours of such a file come a moment after its text. They move with your edits. A **private** file (your deny
  list, a secret, or one that git keeps out) sends no text to the extension: it says "Private: its text does not go
  to this extension." When the parser fails two times, the file says so; run **Try colours again**. Such a file has
  no folding, and a preview of a paste has no colours.
- **Turn off in this project** writes the setting `packs.off` for this project. A window with no project has the same
  lists and pages, without this button.
- In a narrow tile one of the list and the page shows. **Back to the list** goes back.
- The x of a question, or `Esc`, takes the question away. An installation that runs goes on; only **Stop** ends it, with its download at once,
  and a press on its words in the status bar shows the question again.
- When an installation fails, the question says why, one time for the languages that failed for the same reason.

The list comes with the download, so **Available** works with no network; the button that gets the list again brings
the newer one. A language that you removed comes back with no network. An extension for which there is no parser for
your computer says "Not for this computer yet".

The list comes from the hub. **Install**, **Update**, **Remove**, **Stop** and the button that gets the list again
change what is on this machine.
