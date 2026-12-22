# Server Experiments for Calagopus

This extension lets superusers create isolated copies of existing servers, so that mod updates, config changes, and world generation can be tried out without touching the original. Each experiment is a separate server with its own files, ports, and limits. It never shares a volume, database, or port with the server it was copied from.

## What it does

- Copies a stopped server, or restores one of its backups, onto any node. A running server cannot be copied directly, because copying a world while it is being written can corrupt the copy. The extension never stops the original for you.
- Lets you choose what to copy. A world can be copied, left out, or reduced to its seed and settings so that it generates new chunks.
- Checks disk space, free ports, and the state of the original before anything is copied, and stops if the original is started during the copy.
- Checks the copied configs for things that could still reach production: Discord webhooks and bot tokens, external databases, proxy secrets, passwords, remote addresses, and ports of the original. The experiment stays suspended until a superuser has reviewed the list.
- Compares the experiment with the moment it was copied and with the original as it is now: configs, scripts, mods, plugins, datapacks, and startup settings. Text files are shown side by side, with secrets replaced by numbers.
- Reverts single items or all of them. Values that the review replaced stay replaced, so a revert never brings back a tie to production.
- Records tests, a verdict, and a conclusion, and exports everything as a Markdown report.
- Stops experiments when they expire. They are only deleted once a superuser confirms it.
- Keeps notes and a history of previous experiments, including their results and the list of what was changed.

It works with any egg, because an experiment uses the egg, image, and startup command of the original.

## Isolation and its limits

Databases, schedules, mounts, and subusers are never copied. These limits are worth knowing:

- **Network.** Calagopus has no per-server firewall, so an experiment can open outgoing connections like any other server. The review finds the usual settings, but it cannot recognize every mod's config. Check what your mods connect to.
- **Shared hardware.** An experiment on the same node as the original shares its CPU, disk, and network. Use another node if you have one.
- **Disk space.** Nodes only report the space of their main disk. If servers are stored on another disk, check its space yourself and confirm it when creating the experiment.
- **Backups.** Wings cannot restore a backup to a suspended server, so the experiment is briefly not suspended during a restore. It is not started, and it is locked again afterwards.
- **Other administrators.** An experiment is a regular server. Administrators who may manage all servers can also open it through the panel's own pages, and unsuspend it there. The extension suspends it again if it has not been reviewed.

## Comparing and reverting

Right after copying, the extension remembers a hash of every tracked file and keeps the text of the configs and scripts, encrypted with the panel's key. It deletes them together with the experiment's server.

- Worlds, player data, logs, and caches are not compared. A new date or order in a `.properties` file does not count as a change, because Minecraft rewrites those files on every start.
- Only text is kept. A removed or replaced mod is copied back from the original, which works as long as the original still has exactly that file.
- The experiment has to be stopped before a revert, because a running server overwrites its files when it stops.
- Experiments that were created with `1.0-alpha.1` cannot be compared.
- Secrets are recognized by their format and by the name of their setting. Read a report before you share it, and keep secrets out of your notes.

## Access

Every route requires a signed-in superuser. API keys and administrators with a role are refused, and nothing can be changed while impersonating another user.

## Settings

The extension's card on the admin extensions page has the number of experiments that can exist at a time, the default expiry, and the share of disk space that has to stay free.

## Package and install

The repository root is the extension archive root. Package `Metadata.toml`, `LICENSE`, `backend/`, `frontend/`, and `migrations/` into a `.c7s.zip` archive with those paths at the archive root, then install it through the Calagopus extension manager. The target panel must satisfy the version requirement in `Metadata.toml` and support extension management.

On pushes to `main`, the GitHub Actions release workflow reads `version.yaml`. With `run: true` it increments the version, builds the archive with the matching backend crate version, commits the new `version.yaml`, and attaches the `.c7s.zip` package to the GitHub release. With `run: false` it does nothing.
