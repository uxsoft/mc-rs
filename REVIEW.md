# Code review of mc-rs

Reviewed 2026-12-26 at commit `43d779c`, covering all of `src/`. Line numbers refer to that commit. "Fixed" means the change is in this worktree and passes the local Linux x64 tests.

## Verdict

**Keep the architecture.** Typed `VfsPath` locations over a `FileSystem` trait, staged writes, plain worker threads, and one UI thread suit this app. It needs no async runtime, crate split, or rewrite.

Three areas were weak:

1. **Failures at thread boundaries.** A worker that panicked looked like one that was still running.
2. **`App` did everything.** `app.rs` had 2,071 lines, and each input path had its own idea of which popup was in front.
3. **Work was done per file.** Archives restarted decoding, and FTP logged in again, for every single file.

## Structure after the refactor

```mermaid
flowchart TD
    main --> app
    main --> terminal
    app["app: state, focus, actions, input, dialogs"] <--> ui["ui: drawing, click regions"]
    app --> external["external: editor"]
    app --> panel
    app --> jobs
    app --> viewer
    panel --> task
    jobs --> task["task: workers, panics as errors"]
    viewer --> task
    panel --> vfs
    jobs --> vfs
    viewer --> vfs
    vfs["vfs: paths, FileSystem trait"] <--> task
    vfs --> util
    vfs --- local["local"]
    vfs --- remote["remote: FTP, SFTP, SSH helper"]
    vfs --- archive["archive: zip, 7z, rar, tar, gzip"]
```

`vfs` no longer imports `app`. `app` and `ui` still know each other: `ui` draws the app and records what can be clicked.

## Findings

### High: data loss or a stuck application

| # | Where | What went wrong | Outcome |
|---|---|---|---|
| 1 | `jobs.rs:350` | After a copy-based move, the source was listed again and deleted. A file added during the copy was deleted without being copied. | Fixed. Only copied, unchanged items are removed; the job reports what it kept. |
| 2 | `app.rs:558` | A conflict prompt appearing while you typed took the keystroke: `a` meant "overwrite all". | Fixed. Prompts wait for open dialogs, menus, and quick search, and ignore input for 400 ms. |
| 3 | `app.rs:191`, `244`, `349` | If an archive, connection, or view worker panicked, the UI waited forever and Esc did nothing. A panicking job never finished, so F10 never quit normally. | Fixed. Panics become errors, and Esc returns control at once. |
| 4 | `main.rs:51`, `external.rs:16` | A panic on any worker thread restored the terminal while the app kept drawing. Each return from an external program added another hook. | Fixed. One hook, for the UI thread only. The hook itself has no automated test. |

### Medium: wrong results or failed operations

| # | Where | What went wrong | Outcome |
|---|---|---|---|
| 5 | `vfs/local.rs:37` | Files from FTP, gzip, and some ZIPs arrived with mode `0600`. | Fixed. Umask default locally and through the SSH helper, `0644` over SFTP. The SFTP default has no automated test. |
| 6 | `panel.rs:122`, `213` | During a refresh the cursor jumped, Enter/F2/F3 were ignored, and a deleted item could leave the panel searching for it. | Fixed. Refreshes load off-screen and swap in when complete. |
| 7 | `vfs/local.rs:236` | F2 failed on filesystems without no-replace rename, and for case-only renames on macOS and Windows. | Fixed. The fallback checks first and has a short, documented race. |
| 8 | `viewer/mod.rs:66` | Text starting with `BM`, `P1`–`P7`, or `qoif` was opened as an image. | Fixed. |
| 9 | `jobs.rs:252` | Finished jobs held sessions and archive passwords until exit, contrary to the README. | Fixed. Successful jobs release them; `x` clears the rest. |
| 10 | `vfs/remote/ssh.rs:613` | A host recorded with a different key type was reported as "host key changed". | Fixed. Reconnects with each recorded type; only an exact match is accepted. |
| 11 | `vfs/remote/config.rs:161` | A `Host` block in an included SSH config changed which later options of the parent file applied. | Fixed. |
| 12 | `vfs/remote/config.rs:45` | With `USER` unset, SSH URLs failed even if the SSH config set `User`. | Fixed. Found while testing. |
| 13 | `vfs/remote/helper.py:112` | A remote `fsync` longer than 10 s made a large upload look failed. | Fixed. The helper reports that it is alive. |
| 14 | `vfs/remote/helper.py:36`, `vfs/remote/ftp.rs:97` | One file vanishing failed a whole SSH listing. FTP servers whose `LIST` starts with `total N` could not be browsed. | Fixed. |
| 15 | `archives.rs:216`, `264`, `285`, `292`, `325` | One symlink made a whole archive unreadable, which excludes many ordinary source tarballs. | Fixed. Such entries are listed but blocked, and copies report how many were skipped. |
| 16 | `archives.rs:39`, `403` | Any `:` in a name, or a repeated name, rejected the whole archive. | Fixed. `:` is allowed on Unix, the last duplicate wins, and unsafe paths stay hidden and are counted. |
| 17 | `archives.rs` (tar) | A tar cut off inside a member could be read as complete. | Fixed. This is an error now. Found while replacing libarchive. |

### Performance

| # | Where | What was slow | Outcome |
|---|---|---|---|
| 18 | `archives.rs:649` | Every file copied from a tar.gz or solid 7z/RAR restarted decoding from the beginning, and was decoded twice. | Fixed. One pass for all files; a second pass only when opening one encrypted member. |
| 19 | `vfs/remote/ftp.rs:62` | Every FTP operation logged in again. | Fixed. One idle connection is reused. |
| 20 | `vfs/remote/ssh.rs:42` | Every SSH-helper operation started Python on the server. | Fixed. One helper process serves short operations. |
| 21 | `jobs.rs:350` | Moves within one FTP or SSH-helper server downloaded and re-uploaded everything. | Fixed. They use a rename on the server. |
| 22 | `vfs/mod.rs:124` | `FileSystem::id()` allocated a string for every path comparison, on every frame. | Fixed. |

### Structure and interface

| # | Where | Problem | Outcome |
|---|---|---|---|
| 23 | `app.rs` | One file held state, input, dialogs, search, and mouse handling. Drawing and key handling disagreed on whether a menu or a dialog was in front. | Fixed. Split into modules with one `focus()` order. |
| 24 | `app.rs:1259` | Mouse handling repeated the layout as fixed coordinates. | Fixed. Drawing records the clickable regions. |
| 25 | `app.rs:579` | Input handlers needed a real terminal, so they were hard to test. | Fixed. They queue effects instead. |
| 26 | `app.rs:1454` | Moving the mouse changed the active panel, although the README says you click to focus. | Fixed. |
| 27 | `external.rs:46` | Enter needed `cat`, also on Windows. | Changed as you decided: Enter opens the built-in viewer. |
| 28 | `archives.rs:4` | libarchive was a system dependency on every platform, used only for tar. | Replaced with the Rust `tar` crate. |
| 29 | `.github/workflows/ci.yml`, publish job | Third-party actions were referenced by movable names in the job that holds the crates.io token. | Fixed. Pinned to commits. |

## Roadmap (not done)

In suggested order:

1. **Release on tags.** Every push to `master` currently publishes to crates.io.
2. **Audit dependencies in CI**, for example with `cargo deny`. The app parses untrusted archives, images, and PDFs.
3. **Pipelined SSH transfers.** Each 64 KiB chunk waits for a round trip. At 50 ms latency that limits a transfer to about 1.3 MB/s.
4. **Overwriting over SFTP on OpenSSH.** The rename used today cannot replace a file there. OpenSSH offers its own extension for it.
5. **Remote names that are not UTF-8.** One such name can make its folder unusable.
6. **More formats:** tar.xz, tar.zst, and tar.bz2.
7. **FTPS.**
8. **Smaller limits:** looking up one FTP file lists its whole parent folder, and RAR files that are remote or inside another archive are limited to 64 MiB.

The question of replacing the viewer with [BiteFoundry/preview](https://github.com/BiteFoundry/preview) is settled: the built-in viewer gained SVG, HTML, and Office previews instead. See the last entry in [PLAN.md](PLAN.md).

## Checks

Run on Linux x64: formatting, Clippy with warnings as errors, all Rust tests, and the terminal, archive, viewer, large-directory, SSH-helper, and FTP/SFTP/SSH suites.

Not run: `tests/openssh_server.py` (no `sshd` here), and anything on macOS, Windows, or Linux ARM64. The CI changes, including the Windows build without vcpkg, take effect only after a push.
