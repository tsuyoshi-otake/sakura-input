# installer/

Inno Setup packaging. This is the one place the full-scratch rule does not
apply (DESIGN 3.1): commodity install machinery is not worth reimplementing,
and getting it wrong is how an IME bricks somebody's ability to type.

| File | Phase | Purpose |
|------|-------|---------|
| `setup.iss` | 1 | Inno Setup script — layout, registration, uninstall |
| `out/` | — | Build output; git-ignored |

Related files elsewhere in the tree, listed here because they only make sense
together with this script:

| File | Phase | Purpose |
|------|-------|---------|
| `../.github/workflows/installer.yml` | 1 | Build the x64 release and the x86 text service, package both with Inno Setup, upload `sakura_setup.exe` |
| `../scripts/vm-smoke.ps1` | 1 | Install → type → uninstall → verify typing still works, against a disposable VM snapshot (DESIGN 12.2) |

Properties the script must hold to, learned from how IMEs fail:

- **Uninstall order is a safety property.** At
  `CurUninstallStepChanged(usUninstall)`, the SYSTEM cleanup task is removed and
  then the language profile is withdrawn before any file deletion. A nonzero
  deregistration result restores the cleanup task and aborts Uninstall, so no
  live registration can be left pointing at files the same run deletes.
- **Runtime files are versioned side by side.** Both TSF DLLs, engine, renderer,
  settings payload, dictionary, and notices are copied below
  `versions/<version>-<build-id>`. The stable root tools register both DLLs
  explicitly after the copy, so a host process may keep an older image loaded
  without blocking activation and a normal update does not require a reboot.
  Obsolete version directories are removed on a best-effort basis after the
  switch. A directory whose DLL is still mapped is left for the hidden
  `Sakura Input Maintenance\Payload Cleanup` task, which runs as SYSTEM at
  every logon and retries without elevating the interactive IME task.
- **Updates preserve both scheduled tasks.** Their actions use stable root
  bootstraps, so deleting and recreating either task before copying payloads
  only creates a failure window. The updater starts Setup normally and lets
  Inno perform UAC elevation, which preserves the original-user token used for
  fresh per-user registration; existing logon tasks are not rewritten.
  `--enable-profile` also waits for the stable logon bootstrap after the update,
  so the newly active engine and renderer start in the current desktop instead
  of waiting for the next sign-in. It runs that bootstrap as the logon task
  through Task Scheduler rather than as its own child, so closing the shell or
  job that started Setup (for example `Start-Process -Wait` from an agent
  session) does not also kill the engine and renderer (#252). That guarantee
  holds only when Task Scheduler accepts the run request. If the task cannot
  be run at all (missing, disabled, or the service unreachable), regtool falls
  back to starting the bootstrap as its own child, and that session's engine
  and renderer stay tied to Setup's caller until the next sign-in. Once the run
  request is accepted, a timeout or an unreadable result is a failure, never a
  second direct start.
- **Two install-time preconditions gate everything else (DESIGN 3.2/12.2).**
  `MinVersion=10.0.22000` refuses anything older than Windows 11, and
  `InitializeSetup` refuses a CPU without the AVX + SSSE3 baseline before any
  file is copied. The x64 workspace is built with
  `-C target-feature=+avx,+ssse3` (`.cargo/config.toml`), so installing
  without either feature would let the DLL fault inside every process that
  loads it instead of failing here, cleanly.
- **The install location is restricted to Program Files (issue #360, A1).**
  `NextButtonClick(wpSelectDir)` rejects any directory that is not a subfolder
  of `{autopf}`, and `PrepareToInstall` repeats the same check on `{app}`
  before the existing `sakura_regtool.exe` is executed, so upgrades and
  silent installs of a custom-folder install stop with a localized error
  instead of running user-replaceable code elevated. As defense in depth,
  `sakura_regtool --install-cleanup-task` and `--register` call
  `sakura_install_maintenance::install_location::verify_admin_only_payload`,
  which walks the payload file, every directory up to and including the
  install root, and every ancestor up to the volume root, refusing reparse
  points, non-SYSTEM/Administrators/TrustedInstaller owners, NULL DACLs, and
  non-allowlisted ACEs holding a dangerous right. A folder such as
  `C:\SakuraInput` (which inherits `Authenticated Users: Modify` from `C:\`)
  is therefore refused twice: by the wizard and by regtool itself.
- **The text service matches the host process (#511).** On Windows 11 x64,
  native apps load `sakura_tsf.dll`. A 32-bit application under WOW64,
  including 32-bit PowerPoint, loads `sakura_tsf_x86.dll` from the same
  version directory. They share the x64 engine, dictionary and user state.
  The installer supplies both `--dll` and `--wow64-dll` explicitly.

## Packaging both text services

In addition to the locked x64 workspace release build and dictionary,
build the text service with
`cargo build --locked --release -p sakura-tsf --lib --target i686-pc-windows-msvc`.
Use `pwsh -NoProfile -File ./scripts/build-installer.ps1` to compile Setup.
The script checks both PE architectures and includes both Cargo paths and
hashes in the build ID. The report's `installed_name` distinguishes the
DLLs after the rename. Setup checks both copied hashes before registering
either COM view. Missing or swapped DLLs stop the build.
