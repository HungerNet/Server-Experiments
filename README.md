# Server Experiments for Calagopus

This extension lets superusers create isolated copies of existing servers, so that mod updates, config changes, and world generation can be tried out without touching the original. Each experiment is a separate server with its own files, ports, and limits. It never shares a volume, database, or port with the server it was copied from.

## What it does

- Copies a server, or restores one of its backups, onto any node. The original should be stopped, but you can choose to copy it while it runs. The extension never stops it for you.
- Offers the options of the panel's own form for new servers, filled in from the original: owner, egg, image, startup command, variables, limits, allocations, and more.
- Lets you choose what to copy. A world can be copied, left out, or reduced to its seed and settings so that it generates new chunks.
- Checks disk space, free ports, and the state of the original before anything is copied, and stops if the original is started during the copy, unless you allowed copying it while it runs.
- Checks the copied configs for things that could still reach production: Discord webhooks and bot tokens, external databases, proxy secrets, passwords, addresses of other machines, and ports of the original. The experiment stays suspended until a superuser has reviewed the list.
- Compares the experiment with the moment it was copied and with the original as it is now: configs, scripts, mods, plugins, datapacks, and startup settings. Text files are shown side by side, with secrets replaced by numbers.
- Reverts single items or all of them. Values that the review replaced stay replaced, so a revert never brings back a tie to production.
- Tests Minecraft servers automatically: starts the experiment, measures the startup, loads chosen chunks, watches it, and collects the problems in its log.
- Compares the logs and measurements of up to four test runs, also from different experiments, and shows which problems are new and which are gone.
- Records tests, a verdict, and a conclusion, and exports everything as a Markdown report.
- Applies chosen config changes of a successful experiment to the original, after a preview and an explicit confirmation, and undoes them again.
- Stops experiments when they expire. They are only deleted once a superuser confirms it.
- Keeps notes and a history of previous experiments, including their results and the list of what was changed.

It works with any egg, because an experiment uses the egg, image, and startup command of the original unless you choose others.

## Creating an experiment

- **Settings.** Labels, pinned CPUs, bandwidth limits, and hugepages and KVM passthrough are not taken over from the original, but can be set. Settings that differ from the original are listed as changes of the experiment.
- **Install script.** The egg's install script is skipped, because the files are copied. If you turn it on, it runs on top of the copied files, for example to install another version or loader. Wings only notices a failure that the script reports itself, so check the install log.
- **Running original.** Files that change while they are copied can be damaged in the copy, most likely worlds and databases. The original is only read. Use a backup, or run `save-off` and `save-all flush` in the Minecraft console before copying and `save-on` afterwards.
- **Trash.** Deleted files in the original's trash are never copied, and are not counted in the size.

### How files are copied

Wings, the daemon on each node, copies the files. The panel only starts the copy, and no file passes through it. `cp`, `scp`, and `rsync` are not used.

- **Same node.** Wings copies file by file with `copy_file_range`, four files at a time by default. On filesystems that can share blocks, such as Btrfs or XFS, this can be nearly instant and take little extra space. The files stay independent: changing one never changes the other.
- **Another node.** The original's node streams a compressed archive (`tar.gz`) over HTTP or HTTPS directly to the other node, which checks it with a SHA-256 checksum. The nodes have to be able to reach each other.
- **Backup.** Wings restores the backup with the method it was made with.

Every copy transfers all chosen files. It does not send only differences, and an interrupted copy starts over.

## Isolation and its limits

Databases, schedules, mounts, and subusers are never copied. These limits are worth knowing:

- **Network.** Calagopus has no per-server firewall, so an experiment can open outgoing connections like any other server. The review finds the usual settings, but it cannot recognize every mod's config. Check what your mods connect to.
- **Shared hardware.** An experiment on the same node as the original shares its CPU, disk, and network. Use another node if you have one.
- **Disk space.** Nodes only report the space of their main disk. If servers are stored on another disk, check its space yourself and confirm it when creating the experiment.
- **Backups.** Wings cannot restore a backup to a suspended server, so the experiment is briefly not suspended during a restore. It is not started, and it is locked again afterwards.
- **Other administrators.** An experiment is a regular server. Administrators who may manage all servers can also open it through the panel's own pages, and unsuspend it there. The extension suspends it again if it has not been reviewed.

## Reviewing configs

- **Addresses.** Every value that looks like the address of another machine is listed, whatever its setting is called: IP addresses, hosts, URLs, and lists of them, such as the `[servers]` of Velocity. Names without a port are only recognized by a common ending such as `.net`, or by a setting such as `host`. Links to well-known public services such as Modrinth and GitHub are not listed.
- **Replacing.** Addresses are replaced with the experiment itself (`127.0.0.1`), and secrets with nothing. Velocity does not start without a forwarding secret, so `forwarding.secret` gets a new one.
- **Keeping.** A value that you keep is only kept as long as it stays the same. If it changes, the next scan asks again.
- **Older experiments.** Scan experiments from before `1.0-alpha.5` again, because more addresses are recognized now. Until then, those addresses can show up as changes.

## Comparing and reverting

Right after copying, the extension remembers a hash of every tracked file and keeps the text of the configs and scripts, encrypted with the panel's key. It deletes them together with the experiment's server.

- Worlds, player data, logs, and caches are not compared. A new date or order in a `.properties` file does not count as a change, because Minecraft rewrites those files on every start.
- Only text is kept. A removed or replaced mod is copied back from the original, which works as long as the original still has exactly that file.
- The experiment has to be stopped before a revert, because a running server overwrites its files when it stops.
- Experiments that were created with `1.0-alpha.1` cannot be compared.
- Secrets are recognized by their format and by the name of their setting. Read a report before you share it, and keep secrets out of your notes.

## Testing Minecraft

A test run needs a reviewed experiment that is stopped. It passes if the server starts, loads every chunk, keeps running for the chosen time, stops by itself, and writes no crash report. Errors in the log do not fail a test, because most modpacks log some on every start. Compare them instead:

1. Create an experiment and test it once before you change anything.
2. Change the mods, configs, or version, and test it again.
3. Select both test runs and compare them. Problems that only the second one has are marked as new.

To test a **Minecraft version upgrade**, change the version on the experiment's own startup page and reinstall it there, or replace its files. Each test run shows the Minecraft and loader version it ran with. A world that was opened by a newer version cannot go back, so create a new experiment to start over.

To test **world generation**, enter the coordinates where it failed before. Chunks that exist already are only loaded, so choose to generate them again. This deletes their region files from the experiment, 32 × 32 chunks each, and never from the original.

- Chunks are loaded with the `forceload` command and checked with `execute if block`, which exist since Minecraft 1.13.1. The chunks are released again afterwards. A chunk that takes longer than 90 seconds fails the test.
- The average tick comes from `tick query` (Minecraft 1.20.3 or newer), `forge tps`, or `neoforge tps`. Without players it only shows the server's base load, and newer versions pause while nobody is online.
- A mod is named next to a problem if the stack trace contains its file. That is where to look first, but not always the cause.
- Logs are kept with the test run, with recognizable secrets replaced. Very long logs lose their middle part, and Docker drops lines from servers that log extremely fast. The log marks both. The last moments of a normal stop can be missing, because Wings removes the container right away.
- An experiment keeps up to 30 test runs. They stay in the history after the experiment is deleted.
- Accepting Minecraft's EULA is up to you. An experiment uses the `eula.txt` that was copied.

## Applying changes to the original

This is the only part of the extension that writes to an original server. It repeats config changes, line by line, on the original's current files. It never copies a file over from the experiment, because the review replaced secrets, ports, and addresses there.

1. Choose "It works" on the Results tab.
2. On the Apply tab, choose the changes. Nothing is selected for you.
3. Stop the original. The extension does not stop or start it.
4. Read the preview, which lists every line that changes, and enter the original's name to confirm it. If either server's files change after the preview, it has to be opened again.

What can be applied:

- Only configs. Mods, plugins, datapacks, scripts, and startup settings are listed, but have to be updated by hand. Deleted files are not deleted on the original.
- Nothing inside a world folder, which includes `world/serverconfig`. Lists of players, `eula.txt`, and `.secret` files are left alone too.
- A change is blocked if it touches a secret, port, or address that the review checks, even one that you kept there, contains a port that only the experiment uses, or is in a place that was changed on the original as well.
- `.properties` files are compared by setting, because Minecraft rewrites their order. JSON and TOML files are checked, so a selection that would break them is refused. YAML and other formats are not checked, so read their preview closely.

How it is kept safe:

- The current version of every affected file is stored first, encrypted with the panel's key. Each file is read again right before it is written, and checked afterwards. If anything fails, all files are put back.
- Undo takes the changes back and keeps what was changed elsewhere in the same files since then. If the same places were changed, it changes nothing unless you choose to overwrite those files with the stored version.
- If the panel stops in the middle, the entry is marked as interrupted, and undo restores the files.
- The stored versions stay after the experiment is deleted, until you remove it from the history. They only cover the affected configs, so they do not replace a backup of the server.

## Access

Every route requires a signed-in superuser. API keys and administrators with a role are refused, and nothing can be changed while impersonating another user.

## Settings

The extension's card on the admin extensions page has the number of experiments that can exist at a time, the default expiry, and the share of disk space that has to stay free.

## Package and install

The repository root is the extension archive root. Package `Metadata.toml`, `LICENSE`, `backend/`, `frontend/`, and `migrations/` into a `.c7s.zip` archive with those paths at the archive root, then install it through the Calagopus extension manager. The target panel must satisfy the version requirement in `Metadata.toml` and support extension management. Panel 1.3.0 and newer are excluded until the extension has been tested with them.

On pushes to `main`, the GitHub Actions release workflow reads `version.yaml`. With `run: true` it increments the version, builds the archive with the matching backend crate version, commits the new `version.yaml`, and attaches the `.c7s.zip` package to the GitHub release. With `run: false` it does nothing. Releases wait for each other, and nothing is released unless the checks pass.

## Development

The check workflow runs on every push and pull request. It adds the extension to a checkout of the oldest supported panel version, and then checks the formatting, runs clippy and the tests, checks the types, and builds the frontend.

Never rename or edit a migration that was released, because the panel would run it again or miss the change. New migrations have to sort after the existing ones. The last one is dated `20261225060000`, so use a later date even if that day has not come yet.
