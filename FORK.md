# ShortArrow/zebar

This is ShortArrow's fork of [glzr-io/zebar](https://github.com/glzr-io/zebar).

## What the fork is for

The fork works towards these four aims. #24 serves aim 3, and #23 and #26 serve aim 4.

1. When the desktop's own UI or another program's UI freezes, Zebar is not dragged along.
2. Zebar itself does not become busy.
3. Zebar does not crash.
4. If Zebar crashes all the same, it leaves a log that says where.

## What it does not take in

New features, and changes of behaviour or configuration that serve none of the four points above. Those belong upstream at glzr-io/zebar. Exceptions: fixes for published security advisories in something the app ships.

Differences below that serve none of the aims were merged before this policy was written; they stay until upstream has the same change.

## How upstream changes come in

Upstream main is merged into this fork's main with a merge commit (no rebase, no force push). When upstream ships the same fix as a difference listed below, the fork takes upstream's version and the line is removed.

## Differences from upstream on main

- [#4](https://github.com/ShortArrow/zebar/pull/4): most npm packages with published advisories are updated.
- [#5](https://github.com/ShortArrow/zebar/pull/5): most Rust crates with published advisories are updated.
- [#7](https://github.com/ShortArrow/zebar/pull/7): Zebar is built on a newer Tauri, which closes a published advisory; widgets and the settings window may call only the app commands on a fixed list.
- [#8](https://github.com/ShortArrow/zebar/pull/8): the examples in the shell-util documentation compile. Documentation only.
- [#9](https://github.com/ShortArrow/zebar/pull/9): creating a pack or widget does not write into an existing folder.
- [#10](https://github.com/ShortArrow/zebar/pull/10): deleting a widget keeps the widgets of other packs.
- [#11](https://github.com/ShortArrow/zebar/pull/11): a pack cannot take the name of another pack.
- [#12](https://github.com/ShortArrow/zebar/pull/12), [#13](https://github.com/ShortArrow/zebar/pull/13), [#14](https://github.com/ShortArrow/zebar/pull/14), [#17](https://github.com/ShortArrow/zebar/pull/17), [#18](https://github.com/ShortArrow/zebar/pull/18): when a pack is renamed, it stays shown on its page, its widgets stay in the startup list, open widgets follow, its data is kept when the folder cannot be moved, and the form keeps the focus.
- [#17](https://github.com/ShortArrow/zebar/pull/17): the browser data folders of packs are named after the packs when Zebar starts, where those names are free; the README says how to go back to an older Zebar.
- [#15](https://github.com/ShortArrow/zebar/pull/15): reloading the configs starts the asset server again after a taken port stopped it.
- [#16](https://github.com/ShortArrow/zebar/pull/16): a widget that fails to relaunch does not take the others with it.
- [#19](https://github.com/ShortArrow/zebar/pull/19): the library's functions for sending input to a started command and for stopping it work; a widget can control only the commands its own pack has started.
- [#20](https://github.com/ShortArrow/zebar/pull/20): widgets get the exit code of the commands they start, and, when built with this repository's library, the first output too.
- [#21](https://github.com/ShortArrow/zebar/pull/21): programs started by widgets do not keep the asset server's port.
- [#23](https://github.com/ShortArrow/zebar/pull/23): when the main thread panics, Zebar ends instead of staying frozen, and errors.log says where.
- [#24](https://github.com/ShortArrow/zebar/pull/24): Zebar is built on Tauri 2.13.1, and keeps running when Windows asks for a repaint while the repaints of its windows are being handled.
- [#26](https://github.com/ShortArrow/zebar/pull/26): errors reported by libraries reach errors.log, and identical errors are written there only once a minute.
