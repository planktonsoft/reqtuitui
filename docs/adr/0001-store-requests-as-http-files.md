# Store requests as `.http` files, JetBrains dialect first

Status: accepted (2026-12-03). Issue: #28.

## Context

Requests and environments live in a sled database (`./.reqtuitui_db`). Users can't read, diff, review or commit them, and every compared client (Posting, ATAC, Slumber, Bruno, Yaak, Insomnia Git Sync) stores collections as plain files. Backup, automation, AI-friendly output and import/export all need files first. See `docs/research/product-direction.md`, recommendation 1.

Two formats were on the table:

- **`.http`**: the format JetBrains HTTP Client, VS Code REST Client and the Neovim clients already read. JetBrains publishes a spec (CC BY 4.0). Users ask competitors for it (Bruno #1537, ATAC #109), and Bruno refused it.
- **`.hurl`**: reqtuitui as the interactive TUI on top of the `hurl` crate. Captures, asserts and reports come free, but it adds libcurl beside reqwest, and fewer editors read `.hurl`.

## Decision

Requests are stored as `.http` files in the project directory, following the **JetBrains dialect** first:

- Environments in `http-client.env.json`; secrets in `http-client.private.env.json`, which is git-ignored. Both files live in the `http/` folder.
- Requests separated by `###` lines; the text after `###` is the request's name, else a `# @name` / `// @name` directive.
- REST Client syntax is read where it doesn't clash with JetBrains (for example `# @name`).
- Response handlers (`> {% %}`) and JS scripts are kept in the file untouched but not run yet; running them is later work.

The files are the source of truth. sled stays only for history and UI state, if at all.

**Folders.** The workspace is the `http/` folder of the directory the app starts in, not the whole directory, so other `.http` files in a project (test fixtures, docs) stay out of the sidebar. A directory is a folder, and a `.http` file is a folder of its requests, because people who write `.http` files by hand group several requests in one file. Requests directly in a folder go in that folder's own file, `<dir>/<dir name>.http` (`requests.http` at the root), whose requests show directly in the folder; this keeps the tree the same after a restart. Folders can't go inside a `.http` file. The other option, one request per file, was simpler to save but doesn't match how most `.http` files are written.

**Secrets.** Secret values stay in `http-client.private.env.json`, not in the sled database (decided 2026-12-04; see `docs/research/environment-secrets.md`). sled doesn't encrypt, so it is no safer than a git-ignored file, and only the file lets `{{token}}` resolve in JetBrains IDEs too. The app writes the file readable by its owner only and adds it to `http/.gitignore` when it first writes it; it writes that ignore entry without asking because `http/` is the app's own folder and the file exists only to stay out of git. Environments in the database move to the files once, with every value in the private file, since older versions didn't mark secrets. An OS keychain can come later as an opt-in.

**Lossless editing.** A file is kept as the text it was read from, split into `###` blocks. Printing a file that wasn't edited gives back the same bytes. Editing a request rewrites only that request's block, so comments, spacing, variables and handlers the app doesn't understand survive a save. Env files keep keys the app doesn't use (`$shared`, objects) and the JSON type of values that didn't change, and a file is written only when its content changed.

## Consequences

- Teams can commit, diff and review requests, and open the same files in JetBrains IDEs, VS Code or Neovim.
- `.hurl`'s free asserts and reports are given up; chaining and asserts will follow JetBrains handlers (`client.test`, `client.global`) instead of a new dialect.
- Existing sled data needs a one-time move to files.
- Resterm already reads `.http` in a terminal; JetBrains compatibility (env files, handlers) is the stated difference, and it can narrow.
