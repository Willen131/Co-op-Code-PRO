# Running Co-op Code in the background

On Linux, macOS, and Windows, Co-op Code can run as a service for your user so you
do not need to keep a terminal open.

## Manage the service

Install the `coop-code` CLI first ([Install Co-op Code](./install.md#the-coop-code-command)), then
run these commands on the machine that will host Co-op Code:

| Task                                  | Command                       |
| ------------------------------------- | ----------------------------- |
| Set up access from your other devices | `coop-code up`                |
| See how your other devices reach it   | `coop-code status`            |
| Install and start                     | `coop-code service install`   |
| Inspect status and log location       | `coop-code service status`    |
| Move to a newer release               | `coop-code update`            |
| Restart                               | `coop-code service restart`   |
| Stop and remove from startup          | `coop-code service uninstall` |

Uninstalling the service leaves your projects, threads, and settings intact.
Running `coop-code service install` again repairs a service that `coop-code service status`
reports as broken.

`coop-code update` downloads the newest release on your channel and switches `coop-code`
and the service to it. Restarting interrupts running agent turns, terminals,
and remote clients, so it asks first; answer no and the service keeps running
the old version until you run `coop-code service restart`. Pass `--yes` from a
script. A server you started by hand is left running; stop and start it again
to pick up the new version. Wait for any remote update already in progress
before updating; to match a remote client's version, follow
[Updating Co-op Code](./updating.md).

Pass an exact version (`coop-code update 0.0.42`) to pin one, `--channel nightly` to
switch trains, or `--allow-downgrade` to move backwards. `preview` is a
maintainers' test train: its builds can be broken and are never offered as
updates, so the installer and `coop-code update` ask for confirmation before
installing one.

`coop-code uninstall` removes the background service, the `coop-code` launcher, and the
downloaded versions after showing you the list and asking once. Your projects,
threads, and settings under `~/.coop-code/userdata` are kept, along with `service.env`
under Co-op Code home. Pass `--yes` from a script.

## Access on this machine

Open the local server on its loopback address. Run `coop-code status` to inspect the service configuration.

## Configure the service environment

Put custom environment variables in `service.env` under the service's Co-op Code home
directory, normally `~/.coop-code/service.env`. This file survives service installation
and updates. For example:

```dotenv
COOP_CODE_PORT=3773
COOP_CODE_HOST=127.0.0.1
```

Use `KEY=VALUE` entries, quoting values that contain spaces or `#`. Values are
literal: shell commands and variable expansion are not evaluated. Entries
override the inherited service environment, except for `PATH`, `COOP_CODE_HOME`,
`COOP_CODE_BOOT_SERVICE_UNIT`, and `COOP_CODE_SERVICE_LAUNCHER_CONTEXT` (including case variants).

Run `coop-code service restart` after changing the file. Changes apply when the service
starts again; switching the server version alone keeps the current values.
For a service installed before env-file support, run `coop-code service install` once
with an up-to-date CLI.
A missing file is ignored; other read failures stop service startup.
If the file contains credentials, restrict access to that file with `chmod 600`
(for the default Co-op Code home, `chmod 600 ~/.coop-code/service.env`).

## Platform support

Linux needs systemd user services. Setup enables lingering so Co-op Code starts at
boot and keeps running after logout. If this needs administrator permission,
setup prints a recovery command before changing the service.

macOS starts the service when you log in and stops it when you log out. Keep the
Mac logged in and awake for unattended remote access. Installing over SSH while
nobody is logged in at the Mac's screen can fail at the final start step; the
service is still installed and will start at the next login.

Windows starts the service when you log in and stops it when you sign out. It
runs without a window as the `coop-<domain>-<user name>` task in Task Scheduler, and Task
Scheduler starts it again within a minute if it exits. Lock the screen instead
of signing out, and keep the PC awake, for unattended remote access. Installing
over SSH while nobody is signed in at the PC can fail at the final start step;
the service is still installed and will start at the next sign-in.

## Keep the server responsive when agents use all memory

On Linux, agents already run with lower priority than the server. When they
fill the machine's memory, though, the kernel may still slow down or stop the
server, because only an administrator can reserve memory for it. Run, as your
normal user:

```sh
coop-code service protect
```

It shows the system settings it will change, asks before applying them, and
then asks for your sudo password. If the machine runs Tailscale or SSH, it
also offers to protect them, so you can still reach the machine. Memory
protection takes effect at once. The server's protection from the kernel's
out-of-memory killer takes effect after `coop-code service restart`. `coop-code service status` reports whether
the protection is in place, and `coop-code service protect --undo` removes it.

## Troubleshooting

Start with `coop-code service status` on the host. It prints the log path and, on Linux,
checks whether the installed service is running, enabled, and allowed to survive
logout.

If it stops when your SSH session closes, check for `linger-disabled`. An
administrator can enable lingering with:

```sh
sudo loginctl enable-linger "$(id -un)"
```

Over SSH, allow sudo to prompt:

```sh
ssh -t your-server 'sudo loginctl enable-linger "$(id -un)"'
```

Then retry service setup as your normal user. Run only the `loginctl` command
with sudo; running Co-op Code as root creates a separate installation and Connect
identity. Without administrator access, run `coop-code serve` in a terminal and keep
that session open.

| Status problem                          | Next step                                                                                                                      |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `linger-unavailable`                    | Run `loginctl show-user "$(id -un)" --property=Linger` and check that systemd-logind is available.                             |
| `user-manager-unavailable`              | Run `systemctl --user status` in a login session for the service user; check your distribution's systemd user-session support. |
| `service-disabled` or `service-stopped` | Read the log and, on Linux, `systemctl --user status coop.service`, then use the repair command printed by Co-op Code.         |
| `restart-pending`                       | A newer version is installed but the service still runs the previous one. Run `coop-code service restart`.                     |

On macOS, check **System Settings → General → Login Items** if the service no
longer starts at login. If agent work cannot access Desktop, Documents, or
Downloads, it may need Full Disk Access for the `coop-code` executable listed in
`ProgramArguments` in
`~/Library/LaunchAgents/io.coopcode.desktop.service.plist`.

## Reclaim database space

Co-op Code removes internal history older than a day on its own while it runs;
your conversations are kept. Databases created before this shrank automatically
still hold the freed space on disk until a one-time offline repair returns it
and turns on automatic shrinking. Settings > Maintenance (web and desktop) or
Settings > Maintenance (mobile) suggests the repair when at least 1 GiB can be
reclaimed.

When the desktop app or the background service runs Co-op Code on that machine,
select **Reclaim** in Settings on web or desktop. Co-op Code checks for free disk
space, then stops, repairs the database, and starts again. It is offline while
the repair runs, and running agents stop. If the repair fails, Settings shows
why.

In other cases, such as a server you started by hand, run `coop-code doctor` on the
machine that hosts the environment. It reports the database size and the
space it can reclaim, then asks which repairs to run;
pass `--fix` to run the recommended ones without a prompt (for scripts), or
`--dry-run` to only report. An installed background service for the same data
directory is stopped for the repair and started again afterwards, also when
the repair fails. Quit a server you started by hand, or the desktop app, first:
the repair refuses to touch a database that is in use, and names the server
process that holds it when it can tell. While the repair runs, a server started
for the same data directory, for example by a desktop app connecting over SSH,
is refused until the repair ends. Use `--base-dir` for a different data
directory.

The repair's time grows with the size of the whole database, not only the
space it reclaims, and can exceed an hour on a large database or a slow disk;
`coop-code doctor` shows each step as it runs. It rebuilds the database through a
temporary copy, so it needs free space of about twice the data still in use
(the database size minus the reclaimable space): once in the system temporary
directory (on Linux and macOS, `TMPDIR`, or `/var/tmp` when it is not set) and
once next to the database for its write-ahead log.

If you upgraded from a version before 0.1.0, its database (`state.sqlite`) is
still kept next to the current one so you can roll back. `coop-code doctor` offers to
delete it, but never selects that repair for you and `--fix` skips it: once it
is gone, a version before 0.1.0 starts with no threads or settings. It does
not offer to delete it while any project or thread you have not deleted is
missing from the current database, so the old file stays available for
recovery.
