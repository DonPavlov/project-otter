# Project Otter: rules for agents

- After every push to `main`, install that exact build locally: from a clean tree run
  `tools/install.sh` (release build of the pushed commit to `~/.local/bin/otter`); with
  uncommitted work, build it from a worktree of the pushed commit instead. After a release is
  published, install the release binary: `gh release download vX.Y.Z -p otter-linux-x86_64`
  into a scratch folder, then `tools/install.sh <that file>`. Check `otter --version` afterwards.
- The installed app checks GitHub releases itself and offers the update; keep that working
  (`auto_check_app_update`, `update_url`), and publish releases with the assets it looks for.
- Tests never touch the user's pens, settings or desktop: temp `OTTER_HOME`, `OTTER_MOUNTS`,
  `OTTER_NO_AUTOMOUNT=1`, `env -u WAYLAND_DISPLAY`, `APPIMAGELAUNCHER_DISABLE=1`
  (`tools/test-all.sh` and `tools/gui-mcp/` set all of these).
- Never run fsck or a filesystem repair on a tiptoi pen.
- Run `tools/test-all.sh` before every push.
