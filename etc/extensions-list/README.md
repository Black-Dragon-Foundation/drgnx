# The extensions of drgnx

[drgnx](https://github.com/Black-Dragon-Foundation/drgnx) is a code editor. The editor itself knows no language: Rust,
Python, Markdown and the others are extensions. This repository is the list of them.

It holds no program and no code of an extension. It holds one file with facts, `list.toml`, and a signature over that
file, `list.toml.sig`. Each extension lives in a repository of its own. The list says where that is, which commit of it
drgnx takes, and which hash its files must have.

You do not need to download anything here. drgnx reads the list itself.

## Get an extension

1. Open a project. When it has files of a language that is not installed, a strip over the text says so. Press
   **Choose…**, look at the question, and say yes.
2. Or run **Extensions** from the command palette. The page shows what is installed, what has an update, and what is
   available. Choose a language to see its parts and what it can reach, then press **Install**.

A list comes with each download of drgnx, so **Available** works with no network. The button that gets the list again
reads the newest one from this repository. drgnx reads no other file of this repository.

An extension brings one or more of these: colours, definitions for the search, a language server, a formatter, a
debugger. It does not bring the program of a language server: you install that program yourself, and you allow it to run.

Most languages need a parser that is ready for your computer. The list has ready parsers for Linux on x64 now. On
another computer the page says "Not for this computer yet".

## Two kinds of rows

| In `list.toml` | What it is | What drgnx does |
|---|---|---|
| `[[extension]]` | an extension of drgnx, from one of the `drgnx-ext-NAME` repositories | It takes the one commit that the row names. If the files do not have the hash of the row, it installs nothing. |
| `[[other]]` | an extension of somebody else, who asked us to name it here | It shows the name and the address under **Not checked by drgnx**. It fetches nothing before you press **Add…**. |

An `[[other]]` row is an announcement and not a recommendation. We did not check the extension, and the row has no
commit and no hash. When you press **Add…**, drgnx reads the files at the address and shows a card: the address, the
parts, and what the extension can reach. It installs the extension only after your yes to that card. Read it.

You can also add an extension that is not in the list: **Add by address** on the same page takes the address of its
repository.

## What the signature says

`list.toml.sig` proves two things:

- The list came from a holder of one of our two keys, and nobody changed a letter of it.
- For an `[[extension]]` row, the files that drgnx installs are exactly the files that we signed for, because their hash
  is in the list.

It does not prove that an extension has no faults. It also does not make an `[[other]]` row ours: there the signature
covers only the words of the announcement.

drgnx has the two public keys built in and refuses a list that neither of them signed. It also refuses a list that is
older than the one that it has.

### Check it yourself

These are the two public keys. The second one is the spare. When drgnx has taken a list of the spare key, it takes no
list of the first key any more.

```
ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIE/CL1k/tFFZM3+bT5gl3pqCX6OoE+b56PMZSOlFEJUJ drgnx-list-1
ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICmxp5b+yc+9c5c/dxzfmNCjNIJ+MmNNfMBK/DUvPBYG drgnx-list-2
```

Compare them with
[`etc/extensions-list/keys.pub`](https://github.com/Black-Dragon-Foundation/drgnx/blob/main/etc/extensions-list/keys.pub)
in the repository of drgnx. A key that you read only beside the thing that it signs proves little. Then run this in a
checkout of this repository:

```sh
cat > drgnx-keys <<'KEYS'
drgnx ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIE/CL1k/tFFZM3+bT5gl3pqCX6OoE+b56PMZSOlFEJUJ
drgnx ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAICmxp5b+yc+9c5c/dxzfmNCjNIJ+MmNNfMBK/DUvPBYG
KEYS
ssh-keygen -Y verify -f drgnx-keys -I drgnx -n drgnx-extensions -s list.toml.sig < list.toml
```

`ssh-keygen` answers `Good "drgnx-extensions" signature for drgnx`. If it says anything else, do not trust the list, and
tell us.

## Make an extension

[AUTHORS.md](AUTHORS.md) goes from an empty folder to an extension that other people can add. It also says how to get
yours into the list.

## Report a harmful extension

Do not open a public issue for it. Report it in private at
<https://github.com/Black-Dragon-Foundation/drgnx/security/advisories/new>. Give the name and the address of the
extension, its version or commit, and what it does.

- **One of ours:** we mark the version as withdrawn in the next list. drgnx then does not install that version, and does
  not go back to it.
- **One of somebody else:** we take its row out of the next list. That removes it from no computer. To remove it from
  yours, press **Remove** on its page. Tell the host of its repository, too.

A fault that harms nobody, such as a wrong colour, is a normal issue: in the repository of the extension when it is one
of ours, and with its author when it is not.

## Licence

The files of this repository are under the Apache License 2.0 ([LICENSE](LICENSE)), with one exception: the query in
[AUTHORS.md](AUTHORS.md#the-licence-of-the-query) is adapted from another project and is under the MIT licence, which
stands there. Each extension has a licence of its own, in its own repository.
