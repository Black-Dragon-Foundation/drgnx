# Large files

The editor shows a file of any size, read only. It does not load the file into memory: it reads the part that shows.

- A file above 64 MB shows its first lines at once. The rest comes a moment later, and the scroll bar then has its
  whole length. `ctrl+end` before that goes to the end of the lines that are there.
- A file above the setting `view.highlight-above` has no syntax colours. A notice says so.
- When the file changes on the disk, the editor reads it again and keeps the line at the top.
- When the file is deleted while it shows, the last text stays and a notice says so.
