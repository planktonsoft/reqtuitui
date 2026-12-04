# reqtuitui: where environment secrets should live

Research date: 2026-12-04. Issue: #28. Repo claims cite file paths in this checkout (after commit `4e80818`). Source code links point at each project's default branch as read on that date and will drift.

Network limits: `www.jetbrains.com`, `docs.usebruno.com`, `developer.konghq.com` and `docs.rs` were not reachable from this session. Bruno, Insomnia, Yaak, Slumber, Posting, Hurl, Electron, keyring-rs and git were read from their source or docs repos on GitHub instead. **JetBrains claims come from web-search snippets of jetbrains.com and youtrack.jetbrains.com pages, not from the full pages.** They are marked *(snippet)*.

## Recommendation

**Use option (a): read and write JetBrains' `http-client.private.env.json`, next to `http-client.env.json`, as the only place reqtuitui keeps secret values. Do not keep secrets in sled. Leave the OS keychain for later, as an opt-in, if users ask.**

Reasons:

1. **sled is not safer.** sled 0.34.7 has no encryption. A test write put the value `sk-SUPERSECRET-123` into `.reqtuitui_db/db` as plain bytes that `grep -a` finds. The files inside the folder are created `0644`; only the folder is `0700`. The app writes no `.gitignore` in user projects, so a plain `git add .` commits the database. The private env file is at the same risk level, and the fixes (owner-only mode, an ignore entry) are the same for both.
2. **Compatibility.** Only the private env file lets `{{token}}` resolve, with no extra setup, in JetBrains IDEs, `ijhttp`, Visual Studio-style tooling that reads JetBrains files, and httpyac. A value in sled or the keychain resolves only in reqtuitui. That breaks the point of ADR 0001, which already says "secrets in `http-client.private.env.json`, which is git-ignored".
3. **The keychain is the only option that encrypts at rest, but it is not portable.** On Linux it needs a Secret Service daemon over D-Bus, or it falls back to kernel keyutils, which does not survive a reboot. No other `.http` tool reads it. It can come later as a reference from the private file, not as the store.
4. **The sled database stays sensitive anyway.** It holds the cookie jar (session cookies) and will hold request history. So `.reqtuitui_db` needs an ignore entry whatever happens to secrets.

What reqtuitui should do about git:

- On start, if the directory is in a git work tree, run `git check-ignore -q` on `http/http-client.private.env.json` and `.reqtuitui_db`. If either is not ignored, show a status-line warning naming the file.
- Offer a one-key fix that adds the missing entries to `.git/info/exclude` (local to the clone, nothing to commit) or to the project `.gitignore` (shared with the team). Do not write either file without asking.
- Create the private env file with mode `0600`, as the DB folder is restricted today.
- Warn, more loudly, if the private file is already tracked: `.gitignore` does not affect tracked files.

## 1. What other tools do

| Tool | Where secret values live | Encrypted at rest? | Same store as the plain-text format? | Git protection |
|---|---|---|---|---|
| JetBrains HTTP Client | `http-client.private.env.json` beside the `.http` files or in a parent folder | No | Same format (JSON env file), separate file | IDE keeps it out of its own commits; not in the project `.gitignore` |
| VS Code REST Client | VS Code `settings.json`, or the process env (`$processEnv`), or `.env` beside the `.http` file (`$dotenv`) | No | No env file at all | None documented |
| Visual Studio / ASP.NET Core `.http` | `http-client.env.json.user`, ASP.NET user secrets, Azure Key Vault, or DPAPI-encrypted values | Only the DPAPI and Key Vault providers | Provider objects inside `http-client.env.json` | `.user` files excluded by Visual Studio's own git tooling |
| httpyac | `http-client.env.json` and `http-client.private.env.json`, found by walking up from the `.http` file | No | Same JetBrains files | Not checked |
| Bruno | App's local `secrets` store (electron-store); or `.env` at collection root via `{{process.env.X}}` | Yes (OS-backed when available; see caveats) | No, secret values never go in collection files | Writes a `.gitignore` with `.env*` when creating a collection |
| Posting | `<name>.local.env` and `posting.local.env` dotenv files; shell env | No | Same dotenv format, separate file | Docs tell users to ignore `*.local.env` |
| Slumber | Nothing stored; `env()`, `command()`, `file()`, `prompt(sensitive=true)` fetch values at render time | n/a | n/a | n/a |
| Yaak | `secure(...)` template values, ciphertext inside the workspace | Yes, XChaCha20-Poly1305; master key in OS keychain | Yes, ciphertext travels with the synced files | Ciphertext is safe to commit; teammates share a workspace key |
| Insomnia | "Secret" vars in private environments, encrypted with an account vault key; external vault template tags | Yes | No, private environments are skipped by Git Sync | Private envs never reach git |
| Hurl | `--secret` / `--secrets-file` / `HURL_SECRET_*`, given per run | No storage | No | n/a |

### JetBrains HTTP Client

- Secrets go in `http-client.private.env.json`. Its values override the public `http-client.env.json`. The docs say it may hold "passwords, tokens, certificates" *(snippet)* ([variables](https://www.jetbrains.com/help/idea/http-client-variables.html)).
- Git: the docs say the IDE does not track the private file, but "it is not added to the .gitignore file". If you commit from a terminal or another tool, you must ignore it yourself *(snippet, same page)*. A 2019 ticket shows the IDE-generated `.idea/.gitignore` listing `http-client.private.env.json` and `rest-client.private.env.json` *(snippet)* ([IJPL-103859](https://youtrack.jetbrains.com/issue/IDEA-201596)). So protection depends on the IDE, not on a project file.
- Location: env files in the `.http` file's folder and its parent folders are searched *(snippet)* ([IJPL-66161](https://youtrack.jetbrains.com/issue/IDEA-253417/HTTP-Client-file-not-reading-environment-variables)).
- Vaults: there is no built-in vault support. The request for Azure Key Vault, AWS Secrets Manager and GCP is open and "in progress". The ticket says the private JSON file is currently the only way to give secrets *(snippet)* ([IJPL-65391](https://youtrack.jetbrains.com/issue/IJPL-65391/Add-in-HTTP-Client-support-for-secrets-coming-from-secrets-vaults-Azure-Key-Vault-AWS-Secrets-Manager-GCP-Secret-Manager-...)). Another ticket asks to "make http-client.private.env.json more private" ([IJPL-67277](https://youtrack.jetbrains.com/issue/IJPL-67277/Make-http-client.private.env.json-more-private)); its content was not read.
- Third-party plugins fill the gap: Keeper's `{{$keeper(...)}}` variable ([Keeper docs](https://docs.keeper.io/keeperpam/secrets-manager/integrations/jetbrains-plugin)) and EnvBridge ([plugin page](https://plugins.jetbrains.com/plugin/36341-envbridge)). Neither is part of the HTTP Client.
- No OS keychain storage for HTTP Client env values was found.
- CLI: `ijhttp` takes `--private-env-file` and `-P name=value`, so CI can pass secrets without a file *(snippet)* ([HTTP Client CLI](https://www.jetbrains.com/help/idea/http-client-cli.html)).

### VS Code REST Client

- Environments are defined "directly in Visual Studio Code setting file" under `rest-client.environmentVariables`, with a `$shared` environment ([README](https://github.com/Huachao/vscode-restclient/blob/master/README.md)).
- `{{$processEnv NAME}}` reads a machine environment variable: "A typical use case is for secret keys that you don't want to commit to source control." `%NAME` reads the variable's name from the current REST Client environment, so one request can use a different secret per environment (same README).
- `{{$dotenv NAME}}` reads the `.env` file "which exists in the same directory of your `.http` file" (same README).
- The README does not mention `http-client.env.json` or the private file. So REST Client does not read JetBrains env files.

### Visual Studio and ASP.NET Core `.http` files

Not in the brief, but a third reader of `http-client.env.json` and a precedent for references in it ([ASP.NET Core docs source](https://github.com/dotnet/AspNetCore.Docs/blob/main/aspnetcore/test/http-files.md)):

- User values go in `http-client.env.json.user`, beside the env file. ".user" files "are excluded from source control by default when using Visual Studio source control features".
- A variable can be an object with a `provider`: `AspnetUserSecrets`, `AzureKeyVault`, or `Encrypted` (a Windows DPAPI blob that only the same user on the same machine can decrypt).
- The page warns that `.env` files "might not be excluded from source control by default".
- Whether JetBrains accepts these provider objects without error was not verified.

### httpyac

- Reads `http-client.env.json` and `http-client.private.env.json`, walking up from the `.http` file's folder to the project root, and applies private files last so they win ([intellijVariableProvider.ts](https://github.com/AnWeber/httpyac/blob/main/src/plugins/intellij/intellijVariableProvider.ts)).

### Bruno

- Secret variables: "Bruno stores secrets on your local machine… encrypted using OS level encryption when available or falls back to AES256 encryption." The environment file keeps only the secret's name. Secrets are left out of exports and docs and masked in reports. The CLI does not see them: pass each with `--env-var` ([secret-variables.mdx](https://github.com/usebruno/bruno-docs/blob/main/secrets-management/secret-variables.mdx)).
- The store is an electron-store file named `secrets`, keyed by collection path and environment name ([env-secrets.js](https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/store/env-secrets.js)).
- Encryption: Electron `safeStorage` when available. Otherwise AES-256-CBC with a key hashed from the machine ID and an all-zero IV ([encryption.js](https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/utils/encryption.js)). Any local process that can read the machine ID can derive that fallback key.
- On Linux with no secret store, `safeStorage` encrypts "via hardcoded plaintext password", so items are "unprotected" (`basic_text` backend) ([Electron safeStorage](https://github.com/electron/electron/blob/main/docs/api/safe-storage.md)).
- `.env`: put it at the collection root and reference `{{process.env.NAME}}`. The docs say: "Always add the `.env` file to your `.gitignore`" ([dotenv-file.mdx](https://github.com/usebruno/bruno-docs/blob/main/secrets-management/dotenv-file.mdx)). Global environments read a workspace-level `.env` ([process-env.mdx](https://github.com/usebruno/bruno-docs/blob/main/variables/process-env.mdx)).
- Bruno writes a `.gitignore` starting with `# Secrets` / `.env*` when it creates a collection or workspace ([filesystem.js](https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/utils/filesystem.js), [collection.js](https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/ipc/collection.js), [workspace.js](https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/ipc/workspace.js)).

### Posting

- Environments are dotenv files in layers: `posting.env`, `posting.local.env`, `<name>.env`, `<name>.local.env`. The `.local` layers are "your own values… e.g. secrets". The docs say to ignore `*.local.env` ([environments.md](https://github.com/darrenburns/posting/blob/main/docs/guide/environments.md)).
- Undefined names fall back to the shell environment, "which makes it easy to pull in secrets you already have in your shell" (same page).
- Variables whose names contain `secret`, `password`, `token`, `api_key` and similar are masked in the UI (same page). No encryption.

### Slumber

- Slumber stores no secrets. Templates fetch them when a request is built: `env("VAR")`, `command([...])` (so `pass`, `op` or a keychain CLI can supply them), `file(path)`, and `prompt(sensitive=true)`. `sensitive(value)` masks a value in previews only ([functions.rs](https://github.com/LucasPickering/slumber/blob/master/crates/core/src/render/functions.rs)).
- Its SQLite database holds history and UI state; "there's nothing secret in it" ([database.md](https://github.com/LucasPickering/slumber/blob/master/docs/src/user_guide/database.md)).

### Yaak

- `secure(value)` is a template function: "Securely store encrypted text" ([native_template_functions.rs](https://github.com/mountain-loop/yaak/blob/main/crates/yaak-plugins/src/native_template_functions.rs)).
- Each workspace has a key, wrapped by a master key kept in the OS credential store through the `keyring` crate. The cipher is XChaCha20-Poly1305 ([master_key.rs](https://github.com/mountain-loop/yaak/blob/main/crates/yaak-crypto/src/master_key.rs), [yaak-crypto Cargo.toml](https://github.com/mountain-loop/yaak/blob/main/crates/yaak-crypto/Cargo.toml)).
- The workspace key can be revealed and set by hand, so a team can share it ([manager.rs](https://github.com/mountain-loop/yaak/blob/main/crates/yaak-crypto/src/manager.rs): `reveal_workspace_key`, `set_human_key`). The ciphertext lives in the workspace data, so it can be committed with the rest.

### Insomnia

- Variables of type `secret` are kept under `__insomnia_vault` in the environment and shown masked ([environment.ts](https://github.com/Kong/insomnia/blob/develop/packages/insomnia-data/src/models/environment.ts), [environment-utils.ts](https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/common/utils/environment-utils.ts)).
- They are decrypted with a per-account vault key. The key can be saved in the OS secret storage if the user turns on `saveVaultKeyLocally` ([vault.ts](https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/common/utils/vault.ts), [mask-or-decrypt-vault-data.ts](https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/common/templating/mask-or-decrypt-vault-data.ts)).
- Git Sync skips documents marked `isPrivate` ([ne-db-client.ts](https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/sync/git/ne-db-client.ts)).
- External vault template tags support AWS, Azure Key Vault, GCP, HCP and HashiCorp Vault KV v1/v2 ([external-vault/types.ts](https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/ui/components/templating/external-vault/types.ts)).
- The vault needs an Insomnia account. The docs page that says so was not reachable; this rests on the code reading the key from the user session.

### Hurl

- `--secret NAME=VALUE`, `--secrets-file FILE` and `HURL_SECRET_name` define secrets "to be redacted from logs and report". `--variables-file` and `HURL_VARIABLE_name` define plain variables ([manual.md](https://github.com/Orange-OpenSource/hurl/blob/master/docs/manual.md)).
- Secrets "are not redacted" from responses on standard output, and the JSON report saves raw responses ([templates.md](https://github.com/Orange-OpenSource/hurl/blob/master/docs/templates.md)).
- Hurl stores nothing. The caller supplies secrets each run.

### Pattern

Plain-text tools keep secrets in **a separate plain file in the same format, ignored by git** (JetBrains, Posting, Bruno's `.env`, Visual Studio's `.user`). GUI apps with their own storage encrypt **only when they can reach the OS keychain** (Bruno, Yaak, Insomnia). On Linux, Bruno's fallbacks give little real protection. Only Yaak puts ciphertext in the shared files, and that needs a key-sharing step outside git.

## 2. Is sled safer than a git-ignored plain file?

| Risk | sled (`./.reqtuitui_db`) | `http-client.private.env.json` | OS keychain |
|---|---|---|---|
| Encryption at rest | None. sled 0.34.7's only storage feature is `compression`; its source has no cipher code (`Cargo.toml` features in the crate; [README](https://github.com/spacejam/sled/blob/main/README.md) lists zstd compression and nothing else). Test: a value written to a tree appears verbatim in `db/db`. | None | Yes on macOS (Keychain) and Windows (Credential Manager); on Linux, as good as the Secret Service backend ([keyring-rs v3.6.3 docs](https://github.com/open-source-cooperative/keyring-rs/blob/v3.6.3/src/lib.rs)) |
| Other local users | Folder is set to `0700` (`restrict_to_owner` in `src/storage.rs`). Files inside are `0644` (umask), so copying the folder elsewhere exposes them. | Same risk; reqtuitui can create it `0600` | Protected by OS login |
| Other processes as the same user (scripts, extensions, AI agents) | Readable. Binary, but `grep -a` or `strings` finds values. | Readable | Partly. Electron's [safeStorage notes](https://github.com/electron/electron/blob/main/docs/api/safe-storage.md) say macOS Keychain blocks other apps "without user override", Windows DPAPI does not protect from "other apps running in the same userspace", and Linux "vary between window managers and secret stores" |
| Accidental git commit | Not ignored in user projects. The app writes no `.gitignore` (no `gitignore` in `src/`). The `/.reqtuitui_db` line in this repo's `.gitignore` covers only reqtuitui's own source tree. | Not ignored unless the user or IDE adds it | Not in the work tree |
| Backups and sync | Copied by any backup of the project folder (Time Machine, Dropbox, rsync) | Same | Synced only by the OS keychain (for example iCloud Keychain), if at all |
| Visible to the user | Hidden binary. Users can't see, rotate or delete one secret without the app. | Plain JSON; easy to inspect and rotate | OS keychain UI |
| Survives reboot / headless | Yes | Yes | Linux keyutils store "will not persist across reboots"; Secret Service needs D-Bus and a running daemon (keyring-rs [keyutils.rs](https://github.com/open-source-cooperative/keyring-rs/blob/v3.6.3/src/keyutils.rs), [lib.rs](https://github.com/open-source-cooperative/keyring-rs/blob/v3.6.3/src/lib.rs)) |
| Format stability | sled "is beta… the on-disk format is going to change in ways that require manual migrations" before 1.0 ([README](https://github.com/spacejam/sled/blob/main/README.md)) | JSON | OS-managed |

**AI agents.** A coding agent in the project folder can read either file with a shell command. Its file tools can be told to skip known paths. Claude Code, for example, documents `permissions.deny` rules such as `Read(./.env)` ([settings docs](https://code.claude.com/docs/en/settings)). A fixed, well-known file name is easier to deny than secrets mixed into a database that also holds cookies and history. Neither file is safe from an agent that runs shell commands. Only the keychain keeps the value out of the work tree.

**Conclusion.** sled gives no protection that the private file lacks once that file is `0600` and ignored. It adds two problems: secrets hide in a binary blob users can't review, and the blob is not ignored by default. "It's in a database" mostly hides the secret from the user, not from an attacker.

## 3. Compatibility for a team sharing `.http` files

Assume the request says `Authorization: Bearer {{token}}`.

| Where `token`'s value lives | JetBrains IDE / `ijhttp` | VS Code + REST Client | VS Code + httpyac | Visual Studio | reqtuitui |
|---|---|---|---|---|---|
| (a) `http-client.private.env.json` | Works, no setup | Does not resolve (REST Client reads only VS Code settings) | Works | Not verified | Works |
| (b) sled | Does not resolve | Does not resolve | Does not resolve | Does not resolve | Works |
| (c) OS keychain | Does not resolve (no built-in keychain support; third-party plugins only) | Does not resolve | Does not resolve | Does not resolve | Works |
| Hybrid: private file holds a reference (for example `"token": "keychain:api/token"`) | Sends the literal reference | Does not resolve | Sends the literal reference | Not verified | Works |
| Hybrid: private file holds the value, keychain optional per variable | Works for file values | Does not resolve | Works for file values | Not verified | Works |

- VS Code REST Client needs extra setup under every option: copy the environment into `settings.json`, or use `{{$dotenv}}` / `{{$processEnv}}`. Those change the `.http` text, and JetBrains does not read `$dotenv`. Its last release was in 2022 (`docs/research/product-direction.md`, section 4).
- A keychain reference breaks the other tools in a quiet way: they send the placeholder as the token. If a keychain option is added, it should stay reqtuitui-only and opt-in, and the docs should say the file then only works in reqtuitui.

## 4. Recommendation in detail

**Store of record: option (a).** It matches ADR 0001. It is the only option where teammates in JetBrains or httpyac get working requests from the same folder. It is no weaker than sled on any risk in section 2.

Suggested behaviour (for the #28 environment work):

1. **Files.** Read `http-client.env.json` and `http-client.private.env.json` from the `http/` workspace root. Both JetBrains and httpyac search the `.http` file's folder and its parents, so files at `http/` are found for every request under it. Private values override public ones per environment, as in JetBrains.
2. **Editing.** When the user edits a variable, write it back to the file it came from. A new variable goes to the private file unless the user marks it as shared. Getting this wrong leaks a secret into a committed file, so the default should be private.
3. **Permissions.** Create the private file with mode `0600` on Unix. Keep the `0700` DB folder, and consider `0600` on the files inside.
4. **Git checks** (see Recommendation). Use `git check-ignore -q <path>`, which exits 0 when the path is ignored ([git-check-ignore](https://github.com/git/git/blob/master/Documentation/git-check-ignore.adoc)). This respects `.gitignore`, `.git/info/exclude` and the user's global excludes file. Offer `.git/info/exclude` for a private fix and `.gitignore` for a team fix. git's docs say per-user, per-repo patterns belong in `info/exclude`, and patterns all developers want belong in `.gitignore` ([gitignore](https://github.com/git/git/blob/master/Documentation/gitignore.adoc)). Ask before writing. Bruno writes its `.gitignore` without asking on create; reqtuitui opens existing projects, so asking is safer.
5. **Tracked file.** If `git ls-files --error-unmatch` finds the private file tracked, warn that it is already committed. `.gitignore` will not help, and the secrets may need rotating. git's docs: "Files already tracked by Git are not affected" ([gitignore](https://github.com/git/git/blob/master/Documentation/gitignore.adoc)).
6. **Migration from sled.** Current `EnvVariable` (`src/models.rs`) has `key`, `value`, `enabled` and no secret flag. The move to files can't tell secrets apart. Write every migrated value to the private file and only the environment names (and `accept_invalid_certs` if it moves) to the public file. Users then move non-secrets to the public file. This never leaks a secret into a committed file.
7. **Later, opt-in: keychain.** If users ask, add a per-variable "store in keychain" choice that writes a reqtuitui-only reference and keeps the value in the OS store (keyring crate, as Yaak does). On Linux it must fail with a clear error when no Secret Service is running, not fall back to keyutils, which loses values on reboot.
8. **Not recommended: secrets in sled.** If the user still prefers sled, note that it conflicts with ADR 0001's "secrets in `http-client.private.env.json`". That would need a new ADR, and the DB would need the same ignore entry and file modes anyway.

## 5. Could not verify

- JetBrains docs pages were read only as search snippets: the private-file wording, the `.gitignore` note, env-file search order, `ijhttp` flags and IJPL-65391's status. IJPL-67277's content was not read.
- Whether JetBrains HTTP Client reads OS environment variables directly in `.http` files (a `$env`-style variable). Not checked.
- Whether JetBrains and httpyac tolerate Visual Studio-style `provider` objects in `http-client.env.json`.
- Whether Visual Studio reads `http-client.private.env.json` (its docs cover only `.user` files).
- Where JetBrains keeps per-environment TLS settings (for example a `SSLConfiguration` block), which matters for migrating `accept_invalid_certs`.
- Insomnia's account requirement for the vault, and its external-vault docs, which were not reachable.
- Bruno's docs and code were read at their default branch, not at a release tag. Behaviour may differ in released versions.

## Sources

Repo (this checkout): `docs/adr/0001-store-requests-as-http-files.md`, `docs/research/product-direction.md`, `src/storage.rs`, `src/models.rs`, `src/main.rs`, `src/shell.rs`, `.gitignore`, `Cargo.toml`. Experiment: a scratch crate on `sled = "=0.34.7"` wrote one value and `grep -a` found it in `db/db`; `stat` showed `0644` files.

- JetBrains: https://www.jetbrains.com/help/idea/http-client-variables.html · https://www.jetbrains.com/help/idea/http-client-cli.html · https://youtrack.jetbrains.com/issue/IJPL-65391 · https://youtrack.jetbrains.com/issue/IJPL-67277/Make-http-client.private.env.json-more-private · https://youtrack.jetbrains.com/issue/IDEA-201596 · https://youtrack.jetbrains.com/issue/IDEA-253417/HTTP-Client-file-not-reading-environment-variables · https://docs.keeper.io/keeperpam/secrets-manager/integrations/jetbrains-plugin · https://plugins.jetbrains.com/plugin/36341-envbridge
- VS Code REST Client: https://github.com/Huachao/vscode-restclient/blob/master/README.md
- ASP.NET Core / Visual Studio: https://github.com/dotnet/AspNetCore.Docs/blob/main/aspnetcore/test/http-files.md
- httpyac: https://github.com/AnWeber/httpyac/blob/main/src/plugins/intellij/intellijVariableProvider.ts
- Bruno: https://github.com/usebruno/bruno-docs/blob/main/secrets-management/secret-variables.mdx · https://github.com/usebruno/bruno-docs/blob/main/secrets-management/dotenv-file.mdx · https://github.com/usebruno/bruno-docs/blob/main/variables/process-env.mdx · https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/store/env-secrets.js · https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/utils/encryption.js · https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/utils/filesystem.js · https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/ipc/collection.js · https://github.com/usebruno/bruno/blob/main/packages/bruno-electron/src/ipc/workspace.js
- Electron: https://github.com/electron/electron/blob/main/docs/api/safe-storage.md
- Posting: https://github.com/darrenburns/posting/blob/main/docs/guide/environments.md
- Slumber: https://github.com/LucasPickering/slumber/blob/master/crates/core/src/render/functions.rs · https://github.com/LucasPickering/slumber/blob/master/docs/src/user_guide/database.md
- Yaak: https://github.com/mountain-loop/yaak/blob/main/crates/yaak-crypto/src/master_key.rs · https://github.com/mountain-loop/yaak/blob/main/crates/yaak-crypto/src/manager.rs · https://github.com/mountain-loop/yaak/blob/main/crates/yaak-crypto/Cargo.toml · https://github.com/mountain-loop/yaak/blob/main/crates/yaak-plugins/src/native_template_functions.rs
- Insomnia: https://github.com/Kong/insomnia/blob/develop/packages/insomnia-data/src/models/environment.ts · https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/common/utils/environment-utils.ts · https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/common/utils/vault.ts · https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/common/templating/mask-or-decrypt-vault-data.ts · https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/sync/git/ne-db-client.ts · https://github.com/Kong/insomnia/blob/develop/packages/insomnia/src/ui/components/templating/external-vault/types.ts
- Hurl: https://github.com/Orange-OpenSource/hurl/blob/master/docs/manual.md · https://github.com/Orange-OpenSource/hurl/blob/master/docs/templates.md
- sled: https://github.com/spacejam/sled/blob/main/README.md
- keyring-rs: https://github.com/open-source-cooperative/keyring-rs/blob/main/README.md · https://github.com/open-source-cooperative/keyring-rs/blob/v3.6.3/src/lib.rs · https://github.com/open-source-cooperative/keyring-rs/blob/v3.6.3/src/keyutils.rs
- git: https://github.com/git/git/blob/master/Documentation/gitignore.adoc · https://github.com/git/git/blob/master/Documentation/git-check-ignore.adoc
- Claude Code: https://code.claude.com/docs/en/settings
