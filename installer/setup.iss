; Sakura Input installer (Inno Setup 6, x64compatible syntax).
;
; DESIGN.md 12 is authoritative for the install/uninstall/upgrade flow this
; script encodes; the comments below point at the specific subsection they
; implement rather than repeating it. Everything IME-specific -- the COM
; class, the TSF profile, the per-user input-list entry, the logon task --
; lives in sakura_regtool.exe (crates/sakura-regtool), built on the shared
; sakura_reg crate. This script's job is the commodity half: file copy with
; rollback, upgrade detection, ARP entry, in-use-file handling, and calling
; regtool in the order DESIGN 12.2 specifies (3.1's full-scratch rule
; deliberately excludes packaging tooling, which is why this file exists at
; all instead of a hand-rolled installer).
;
; The OS and engine target Windows 11 x64. In-process text services match
; the host application: native x64 or x86 under WOW64.

[Languages]
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Messages]
ja.WelcomeLabel1=Sakura Input のセットアップ
ja.WelcomeLabel2=Windows の日本語入力を、軽く、確実に。%n%nセットアップを始める前に、作業中のファイルを保存し、入力中のアプリケーションを終了してください。
ja.WizardSelectDir=インストール先
ja.SelectDirDesc=Sakura Input のインストール先を確認してください。
ja.SelectDirLabel3=インストール先は Program Files 内のフォルダーでなければなりません。
ja.SelectDirBrowseLabel=変更する場合は「参照」を選択してください。
ja.WizardReady=インストール内容の確認
ja.ReadyLabel1=次の内容で Sakura Input をインストールします。
ja.ReadyLabel2a=内容を確認して「インストール」を選択してください。変更する場合は「戻る」を選択します。
ja.ReadyLabel2b=内容を確認して「インストール」を選択してください。
ja.FinishedHeadingLabel=Sakura Input の準備ができました
ja.FinishedLabel=Sakura Input のインストールが完了しました。
ja.FinishedLabelNoIcons=Sakura Input のインストールが完了しました。
ja.ClickFinish=「完了」を選択してセットアップを終了してください。

en.WelcomeLabel1=Set up Sakura Input
en.WelcomeLabel2=Lightweight, reliable Japanese input for Windows.%n%nSave your work and close applications that are currently accepting input before continuing.
en.WizardSelectDir=Install location
en.SelectDirDesc=Confirm where Sakura Input will be installed.
en.SelectDirLabel3=The installation folder must be inside Program Files.
en.SelectDirBrowseLabel=Select Browse to change the location.
en.WizardReady=Review installation
en.ReadyLabel1=Sakura Input is ready to install with these settings.
en.ReadyLabel2a=Select Install to continue, or Back to make changes.
en.ReadyLabel2b=Select Install to continue.
en.FinishedHeadingLabel=Sakura Input is ready
en.FinishedLabel=Sakura Input was installed successfully.
en.FinishedLabelNoIcons=Sakura Input was installed successfully.
en.ClickFinish=Select Finish to close Setup.

[CustomMessages]
ja.AppPublisher=Sakura Input 開発チーム
ja.StatusRegisterTextService=Sakura Input のテキストサービスを登録しています...
ja.StatusInstallCleanup=古いペイロードのクリーンアップを設定しています...
ja.StatusConfigureDiagnostics=ローカルのクラッシュ診断を設定しています...
ja.StatusEnableProfile=入力方法に Sakura Input を追加しています...
ja.PostInstallAi=Sakura Input の AI 文章変換を設定する
ja.DirMustBeUnderProgramFiles=セキュリティ上の理由から、インストール先は Program Files 内のフォルダーでなければなりません。
ja.UnsafeInstallLocation=このインストール先は標準ユーザーが変更できるため、登録されたプログラムファイルを置き換えられてしまい、安全ではありません。Sakura Input は Program Files 内にインストールする必要があります。以前のバージョンが Program Files 以外にインストールされている場合は、先にアンインストールしてから Program Files 内に再インストールしてください。

en.AppPublisher=Sakura Input contributors
en.StatusRegisterTextService=Registering the Sakura Input text service...
en.StatusInstallCleanup=Installing payload cleanup maintenance...
en.StatusConfigureDiagnostics=Configuring bounded local crash diagnostics...
en.StatusEnableProfile=Adding Sakura Input to your input methods...
en.PostInstallAi=Configure Sakura Input AI text transformation
en.DirMustBeUnderProgramFiles=For security, Sakura Input must be installed in a folder inside Program Files.
en.UnsafeInstallLocation=This install location can be modified by standard users, which would let them replace registered program files. Sakura Input must be installed inside Program Files. If an earlier version was installed outside Program Files, uninstall it first, then install again inside Program Files.

#ifndef AppBuildId
#define AppBuildId "dev"
#endif
#define AppProductVersion "2.0.45"
#ifndef AppVersionedDir
#define AppVersionedDir "{app}\versions\2.0.45-dev"
#endif
#ifndef IncludeJapaneseWordNet
#define IncludeJapaneseWordNet 0
#endif

; build-installer.ps1 validates the two PE architectures and supplies the
; exact hashes used in the release fingerprint, including after signing.
#ifndef NativeTsfSha256
#error Build both text services with scripts/build-installer.ps1
#endif
#ifndef Wow64TsfSha256
#error Build both text services with scripts/build-installer.ps1
#endif

; The normal installer always includes the content-addressed Sakura reranker.
; A missing, stale, or partially staged payload is a compile-time failure.
#include "..\artifacts\release\neural-payload\neural\sakura-rerank-tiny-v1\manifest.iss"
#if NeuralPayloadCount != 8
#error Sakura reranker installer manifest must describe exactly eight payload files
#endif

[Setup]
; This value is burned into every installed machine's upgrade detection
; (AppId is what Inno's "is this an upgrade of the same product" check
; keys on) and into the Add/Remove Programs registry key name. Regenerating
; it would make every existing install look like a different, unrelated
; product on the next release -- an "upgrade" that is actually a silent
; side-by-side install with two competing TSF registrations fighting over
; the same CLSID. Generated once, kept forever.
AppId={{61D379C9-27DE-45E4-93B9-5871CB71A0CF}
AppName=Sakura Input
; Kept in step with [workspace.package].version in the repository's
; Cargo.toml by hand for now; a release pipeline that reads Cargo.toml is
; out of scope for this v0 script.
AppVersion={#AppProductVersion}
AppPublisher={cm:AppPublisher}
AppPublisherURL=https://github.com/tsuyoshi-otake/sakura-input
VersionInfoCompany=Sakura Input contributors
LanguageDetectionMethod=uilanguage
ShowLanguageDialog=no
LicenseFile=..\LICENSE
DefaultDirName={autopf}\Sakura Input
; A resident text service is not something a user launches by hand, so
; there is nothing worth putting in the Start Menu; [Icons] is omitted
; entirely rather than shipping a shortcut to nothing.
PrivilegesRequired=admin
; Inno 6.3's replacement for the older, narrower "x64" architecture
; identifier: it also matches x64 processes running under Windows-on-Arm
; emulation, which plain "x64" does not. The additional x86 DLL is for
; WOW64 applications only. The engine and installer still require x64.
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Windows 11's first public build. Earlier Windows releases are not a
; supported configuration for this product -- not merely an untested one --
; so Setup refuses to run there instead of leaving a TSF registration on a
; machine this project has never targeted. This is one of two install-time
; preconditions DESIGN 3.2/12.2 name explicitly; the other is the AVX check
; in InitializeSetup below, and both exist for the same reason: an
; unsupported configuration should get a clear refusal before any file is
; copied, not a subtly broken IME afterward.
MinVersion=10.0.22000
OutputDir=out
OutputBaseFilename=sakura_setup
Compression=lzma2
SolidCompression=yes
SetupIconFile=..\assets\sakura-input-icon\sakura-input.ico
UninstallDisplayIcon={app}\sakura-input.ico
WizardStyle=modern dark includetitlebar hidebevels
WizardImageFile=..\assets\sakura-input-icon\sakura-input-installer-image.png
WizardSmallImageFile=..\assets\sakura-input-icon\sakura-input.png
DisableStartupPrompt=yes
DisableWelcomePage=no
; Both TSF DLLs share one version directory. Registration switches only
; after the copy. A host process may keep an older version
; loaded, but the installer never overwrites that mapped image and therefore
; does not need a reboot to activate the new registration.
RestartIfNeededByRun=no

[Files]
; Every runtime payload is copied below a release/build-specific directory.
; The active version is selected only after all files are present, by the
; explicit --dll registration command in [Run]. This is the lock-safe part of
; the upgrade protocol: a host may keep any older TSF image mapped indefinitely
; while the new image is copied and registered beside it.
; Keep both DLLs beside the same engine. The i686 build has the same
; Cargo filename, so it must be renamed inside the version directory.
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_tsf.dll"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion
Source: "..\target\i686-pc-windows-msvc\release\sakura_tsf.dll"; DestDir: "{#AppVersionedDir}"; DestName: "sakura_tsf_x86.dll"; Flags: ignoreversion

; The engine and renderer are launched from the active version directory by
; sakura_logon.exe. They are copied beside the DLL, so stopping the old
; engine is still useful for a clean hand-off but is not required to replace a
; loaded image. The root executables are stable bootstraps and are kept out of
; the version directory so tasks and shortcuts do not change on every update.
; The settings bootstrap dispatches to the versioned payload.
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_engine.exe"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_ai_worker.exe"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_renderer.exe"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_pad_session.exe"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_regtool.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_logon.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_settings.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\sakura-input-icon\sakura-input.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\x86_64-pc-windows-msvc\release\sakura_settings_payload.exe"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion
Source: "..\assets\sakura-input-icon\sakura-input.ico"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion

; The engine maps exactly one shared read-only image from this subdirectory.
; Each version owns its dictionary, so an older engine can finish using its
; image while the new registration is already active.
Source: "..\artifacts\release\system.dic"; DestDir: "{#AppVersionedDir}\dict"; Flags: ignoreversion

; Licenses and the Japanese operator guide are payload, not release-page-only
; links: the notices must remain available offline beside the derived data
; they govern.
Source: "..\LICENSE"; DestDir: "{#AppVersionedDir}\docs"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{#AppVersionedDir}\docs"; DestName: "README-ja.md"; Flags: ignoreversion
Source: "..\docs\guide-ja.md"; DestDir: "{#AppVersionedDir}\docs"; Flags: ignoreversion
Source: "..\THIRD_PARTY_NOTICES.md"; DestDir: "{#AppVersionedDir}\licenses"; Flags: ignoreversion
Source: "..\THIRD_PARTY_LICENSES\mozc-dictionary.txt"; DestDir: "{#AppVersionedDir}\licenses"; Flags: ignoreversion
Source: "..\THIRD_PARTY_LICENSES\smile-chat-public-MIT.txt"; DestDir: "{#AppVersionedDir}\licenses"; Flags: ignoreversion

; The reranker remains isolated from the TSF DLL and engine. The worker and
; ONNX Runtime are sibling files; the model and its strict runtime manifest
; live in the fixed neural subdirectory discovered by the engine.
Source: "..\artifacts\release\neural-payload\mitsume\sakura_nano_worker.exe"; DestDir: "{#AppVersionedDir}\mitsume"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\mitsume\nano\config.json"; DestDir: "{#AppVersionedDir}\mitsume\nano"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\mitsume\nano\english.dat"; DestDir: "{#AppVersionedDir}\mitsume\nano"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\mitsume\nano\model.safetensors"; DestDir: "{#AppVersionedDir}\mitsume\nano"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\mitsume\nano\vocab.json"; DestDir: "{#AppVersionedDir}\mitsume\nano"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\mitsume\nano\lexicon.dict"; DestDir: "{#AppVersionedDir}\mitsume\nano"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\mitsume\NOTICES.txt"; DestDir: "{#AppVersionedDir}\mitsume"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\sakura_neural_worker.exe"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\onnxruntime.dll"; DestDir: "{#AppVersionedDir}"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\neural\sakura-rerank-tiny-v1\model.onnx"; DestDir: "{#AppVersionedDir}\neural\sakura-rerank-tiny-v1"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\neural\sakura-rerank-tiny-v1\continuation.onnx"; DestDir: "{#AppVersionedDir}\neural\sakura-rerank-tiny-v1"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\neural\sakura-rerank-tiny-v1\manifest.json"; DestDir: "{#AppVersionedDir}\neural\sakura-rerank-tiny-v1"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\licenses\onnxruntime-MIT.txt"; DestDir: "{#AppVersionedDir}\licenses"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\licenses\onnxruntime-ThirdPartyNotices.txt"; DestDir: "{#AppVersionedDir}\licenses"; Flags: ignoreversion
Source: "..\artifacts\release\neural-payload\licenses\sakura-rerank-tiny-v1-MIT.txt"; DestDir: "{#AppVersionedDir}\licenses"; Flags: ignoreversion

#if IncludeJapaneseWordNet
; Dictionary details are sourced only from the pinned Japanese WordNet release.
; Keep its license, immutable source lock, and the aggregate notice beside the
; derived system.dic so an offline installation retains its provenance.
Source: "..\THIRD_PARTY_LICENSES\japanese-wordnet-1.1-NICT.txt"; DestDir: "{#AppVersionedDir}\licenses"; Flags: ignoreversion
Source: "..\data\SOURCES.lock"; DestDir: "{#AppVersionedDir}\licenses"; DestName: "dictionary-sources.lock"; Flags: ignoreversion
#endif

[Run]
; Machine-wide registration (DESIGN 12.1/12.2): COM class in both registry
; views, TSF category claims, and the ja-JP language profile, in that order
; (register_all in crates/sakura-reg/src/lib.rs). The explicit --wow64-dll
; path makes the second DLL mandatory even on machines without another IME.
Filename: "{app}\sakura_regtool.exe"; Parameters: "--register --dll ""{#AppVersionedDir}\sakura_tsf.dll"" --wow64-dll ""{#AppVersionedDir}\sakura_tsf_x86.dll"""; Flags: runhidden waituntilterminated; Check: RegisterActivePayload; StatusMsg: "{cm:StatusRegisterTextService}"

; The resident per-user logon task intentionally runs at LUA so it can talk to
; normal-integrity applications. Payload deletion needs administrator rights,
; so a separate hidden SYSTEM task retries it for every logon without showing a
; UAC prompt or elevating the IME engine itself.
Filename: "{app}\sakura_regtool.exe"; Parameters: "--install-cleanup-task"; Flags: runhidden waituntilterminated; Check: InstallCleanupTaskOrAbort; StatusMsg: "{cm:StatusInstallCleanup}"

; Local crash dumps remain on the machine and are never uploaded. Every Sakura
; executable shares the per-user dump directory; WER enforces DumpCount=5 for
; each image and the engine's logon maintenance additionally prunes the shared
; directory. This command is machine-wide and therefore runs before dropping
; back to the original user's token below.
Filename: "{app}\sakura_regtool.exe"; Parameters: "--configure-diagnostics"; Flags: runhidden waituntilterminated; StatusMsg: "{cm:StatusConfigureDiagnostics}"

; Per-user: adds Sakura Input to this account's input list, ensures the stable
; logon task exists, and runs that same stable bootstrap once for the current
; desktop (user_profile::enable + launcher::register_if_missing +
; launcher::run_now_and_wait). An existing task is preserved across updates;
; only a missing task is created. Starting the bootstrap here is required
; because an update stops the old engine before switching payloads, while a
; logon task does not run again until the next sign-in. The bootstrap runs as
; that task, started by the Task Scheduler service, so the engine and renderer
; are not descendants of Setup and do not die with whatever job Setup's own
; caller is in (#252); only a task that cannot be run at all falls back to
; starting sakura_logon.exe directly. This must land in the *signed-in* user's HKCU,
; never the elevated installer's -- under "run as different user",
; SCCM/Intune, or a SYSTEM deployment, the elevated process's HKCU is a
; different hive, and writing there would enable the IME for an account
; nobody is using while install still reports success (DESIGN 12.1).
; runasoriginaluser is Inno's flag for exactly this: it runs the command as
; the account that launched Setup, with whatever UAC elevation was granted
; stripped back off.
;
; It does not cover every deployment shape. A SYSTEM-driven install with no
; interactive user signed in at all has no "original user" to drop back to,
; and in that case regtool's own guard (require_signed_in_user in
; crates/sakura-regtool/src/interactive.rs) refuses rather than silently
; guessing whose HKCU to write into -- this line fails there, on purpose,
; instead of enabling the IME for the wrong account. The complete answer
; for that case is the logon-stub self-repair DESIGN 12.1 describes and
; PLAN.md schedules as an M4 (Phase 5) exit criterion: a task that
; re-applies per-user registration at every sign-in until it sticks. Phase
; 1's regtool already provides the primitives that stub will need --
; --enable-profile is safe to call repeatedly, and the launcher checks whether
; the stable task already exists before attempting a write. It then waits for
; sakura_logon.exe and propagates that helper's exit bitmask, so success means
; the task/profile repair and both process launches completed -- but
; sakura_logon.exe is now that stub: the task launches it first, it reapplies
; both the task definition and the input-list entry, then starts the engine and
; renderer. Every failed step is reflected in its exit bitmask and status file.
Filename: "{app}\sakura_regtool.exe"; Parameters: "--enable-profile"; Flags: runhidden waituntilterminated runasoriginaluser; StatusMsg: "{cm:StatusEnableProfile}"

; The optional post-install step runs the ordinary settings application under
; the original desktop user's token. Provider, endpoint, protected API key,
; transformation style, effort, and trigger key are therefore configured in
; that user's HKCU/Credential Manager rather than the elevated installer's.
; The settings save path performs no network request; an empty key preserves
; any credential from an earlier installation.
Filename: "{app}\sakura_settings.exe"; Description: "{cm:PostInstallAi}"; Flags: postinstall skipifsilent nowait runasoriginaluser

[UninstallRun]
; The safety-critical maintenance-task removal and TSF deregistration run from
; CurUninstallStepChanged(usUninstall), before this section and before file
; removal. They cannot be expressed as side-effecting Check functions here:
; Inno evaluates [UninstallRun] Check parameters while installing the uninstall
; log, which would remove live state during an ordinary upgrade. The event
; handler inspects both exit codes, compensates by restoring maintenance when
; deregistration fails, and calls Abort while that call is documented to stop
; Uninstall.

; Best effort, and deliberately not gated the way --unregister is above: by
; the time execution reaches here the profile is already withdrawn, so a
; stuck engine process is untidy -- it can keep a versioned payload locked
; after the uninstaller has removed registration -- but it is not the brick
; scenario. Failing the whole uninstall over a process that would not exit
; would trade a minor annoyance for a much larger one.
Filename: "{app}\sakura_regtool.exe"; Parameters: "--stop"; Flags: runhidden waituntilterminated; RunOnceId: "SakuraStop"

; Policy removal is best effort and intentionally does not delete dump files.
; Those may contain sensitive composition memory and remain subject to the
; user's explicit /PURGE=1 choice, like every other per-user data file.
Filename: "{app}\sakura_regtool.exe"; Parameters: "--remove-diagnostics"; Flags: runhidden waituntilterminated; RunOnceId: "SakuraRemoveDiagnostics"

[UninstallDelete]
; The active version is selected through registration, not through the
; directory name. Once registration has been removed, deleting every
; versioned payload is safe when no host process still has one mapped. Locked
; files are simply left behind for a later retry; no reboot rename is queued.
Type: filesandordirs; Name: "{app}\versions"
; Remove payloads from installs made before the side-by-side layout existed.
Type: files; Name: "{app}\sakura_tsf.dll"
Type: files; Name: "{app}\sakura_engine.exe"
Type: files; Name: "{app}\sakura_renderer.exe"
Type: filesandordirs; Name: "{app}\dict"
Type: filesandordirs; Name: "{app}\docs"
Type: filesandordirs; Name: "{app}\licenses"

[Code]

const
  PBM_SETBARCOLOR = $0409;
  PBM_SETBKCOLOR = $2001;
  SakuraProgressColor = $005A1E7B;
  SakuraProgressTrackColor = $00323232;

function SetWindowTheme(Window: HWND; SubAppName, SubIdList: String): HRESULT;
  external 'SetWindowTheme@uxtheme.dll stdcall';

procedure PolishWizardPages;
var
  ContentLeft, ContentWidth: Integer;
begin
  { Match Sakura Editor NEXT: remove legacy folder artwork and use the full
    content width on the dark modern wizard. }
  ContentLeft := WizardForm.DirEdit.Left;
  ContentWidth := WizardForm.DirBrowseButton.Left +
    WizardForm.DirBrowseButton.Width - ContentLeft;
  WizardForm.SelectDirBitmapImage.Visible := False;
  WizardForm.SelectDirLabel.Left := ContentLeft;
  WizardForm.SelectDirLabel.Width := ContentWidth;
  WizardForm.SelectDirBrowseLabel.Left := ContentLeft;
  WizardForm.SelectDirBrowseLabel.Width := ContentWidth;
  WizardForm.ReadyMemo.ScrollBars := ssVertical;
end;

procedure ApplySakuraProgressColors;
begin
  if not HighContrastActive then
  begin
    SetWindowTheme(WizardForm.ProgressGauge.Handle, '', '');
    SendMessage(WizardForm.ProgressGauge.Handle, PBM_SETBKCOLOR, 0,
      SakuraProgressTrackColor);
    SendMessage(WizardForm.ProgressGauge.Handle, PBM_SETBARCOLOR, 0,
      SakuraProgressColor);
  end;
end;

// Issue #360 (A1): the registered payload -- the SYSTEM cleanup task's
// sakura_regtool.exe action and the HKLM-registered sakura_tsf.dll -- is
// only safe while a standard user cannot replace it. A folder created
// directly under a drive root (for example C:\SakuraInput) inherits
// "Authenticated Users: Modify" and would give a standard user SYSTEM code
// execution at the next logon, so the install directory is restricted to a
// subfolder of Program Files. The comparison is case-insensitive, both
// sides are normalized to end with a backslash, and the boundary keeps
// "C:\Program FilesX\..." from matching the prefix.
function InstallDirIsSafe(const Dir: String): Boolean;
var
  ProgramFiles, Normalized: String;
begin
  { ExpandFileName resolves "." and ".." so a typed or /DIR=-supplied value
    such as "C:\Program Files\..\SakuraInput" cannot smuggle a directory
    outside Program Files through the plain-text prefix compare. }
  ProgramFiles := AddBackslash(ExpandFileName(ExpandConstant('{autopf}')));
  Normalized := AddBackslash(ExpandFileName(Dir));
  Result := (Length(Normalized) > Length(ProgramFiles)) and
    (CompareText(Copy(Normalized, 1, Length(ProgramFiles)), ProgramFiles) = 0);
end;

function NextButtonClick(CurPageID: Integer): Boolean;
begin
  Result := True;
  if (CurPageID = wpSelectDir) and
    not InstallDirIsSafe(WizardDirValue()) then
  begin
    SuppressibleMsgBox(ExpandConstant('{cm:DirMustBeUnderProgramFiles}'),
      mbCriticalError, MB_OK, IDOK);
    Result := False;
  end;
end;

procedure InitializeWizard;
begin
  PolishWizardPages;
  ApplySakuraProgressColors;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpInstalling then
    ApplySakuraProgressColors;
end;

// DESIGN 3.2: the x64 workspace is compiled with
// -C target-feature=+avx,+ssse3 (.cargo/config.toml). The 128-bit width
// scanner uses SSSE3 `pshufb`, so AVX + SSSE3 is a compatibility floor, not a
// branch. A CPU missing either does not get a graceful fallback: it gets an
// illegal-instruction fault the first time any process loads
// sakura_tsf.dll. That would present to the user as their applications
// crashing, with nothing pointing at the IME as the cause. AVX and SSSE3
// shipped before the Windows 11 hardware baseline and are present on every CPU
// Microsoft supports for Windows 11, so this check should never actually
// fire on a machine that also passes the MinVersion gate above -- it
// exists for the narrow gap between "Windows 11 is running" and "on this
// exact hardware", e.g. a VM whose hypervisor does not pass AVX through.
function IsProcessorFeaturePresent(Feature: Cardinal): Boolean;
  external 'IsProcessorFeaturePresent@kernel32.dll stdcall';

const
  PF_SSSE3_INSTRUCTIONS_AVAILABLE = 36;
  PF_AVX_INSTRUCTIONS_AVAILABLE = 39;
  UNINSTALL_TEARDOWN_NOT_STARTED = 0;
  UNINSTALL_TEARDOWN_RUNNING = 1;
  UNINSTALL_TEARDOWN_COMPLETE = 2;
  UNINSTALL_TEARDOWN_FAILED = 3;

var
  UninstallTeardownState: Integer;

function VerifyNeuralPayloadFile(const RelativePath, ExpectedSha256: String;
  const ExpectedBytes: Int64): Boolean;
var
  Path: String;
  ActualBytes: Int64;
begin
  Path := ExpandConstant('{#AppVersionedDir}\') + RelativePath;
  Result := FileExists(Path) and FileSize64(Path, ActualBytes) and
    (ActualBytes = ExpectedBytes) and
    (CompareText(GetSHA256OfFile(Path), ExpectedSha256) = 0);
  if not Result then
    Log('Sakura reranker payload verification failed: ' + RelativePath);
end;

// Verify every copied neural file before registration switches the active
// side-by-side payload. A mismatch leaves the previous text service active.
function VerifyNeuralPayloadOrAbort(): Boolean;
begin
  Result :=
    VerifyNeuralPayloadFile('{#NeuralPayload0Path}', '{#NeuralPayload0Sha256}', {#NeuralPayload0Bytes}) and
    VerifyNeuralPayloadFile('{#NeuralPayload1Path}', '{#NeuralPayload1Sha256}', {#NeuralPayload1Bytes}) and
    VerifyNeuralPayloadFile('{#NeuralPayload2Path}', '{#NeuralPayload2Sha256}', {#NeuralPayload2Bytes}) and
    VerifyNeuralPayloadFile('{#NeuralPayload3Path}', '{#NeuralPayload3Sha256}', {#NeuralPayload3Bytes}) and
    VerifyNeuralPayloadFile('{#NeuralPayload4Path}', '{#NeuralPayload4Sha256}', {#NeuralPayload4Bytes}) and
    VerifyNeuralPayloadFile('{#NeuralPayload5Path}', '{#NeuralPayload5Sha256}', {#NeuralPayload5Bytes}) and
    VerifyNeuralPayloadFile('{#NeuralPayload6Path}', '{#NeuralPayload6Sha256}', {#NeuralPayload6Bytes}) and
    VerifyNeuralPayloadFile('{#NeuralPayload7Path}', '{#NeuralPayload7Sha256}', {#NeuralPayload7Bytes});
  if not Result then
  begin
    SuppressibleMsgBox(
      'Sakura Input could not verify the neural reranker payload. ' +
      'The existing text-service registration was left unchanged.',
      mbCriticalError, MB_OK, IDOK);
    Abort;
  end;
end;

// Runs before Setup shows its first wizard page, i.e. before anything in
// [Files] is touched. Deliberately checks the full AVX+SSSE3 compatibility
// floor, but not AVX2 or AVX-512: those concrete strategies are resolved at
// startup by sakura-core's CPU-dispatch code (DESIGN 3.2), precisely so that
// machines without them still work.
function InitializeSetup(): Boolean;
begin
  Result := IsProcessorFeaturePresent(PF_AVX_INSTRUCTIONS_AVAILABLE) and
            IsProcessorFeaturePresent(PF_SSSE3_INSTRUCTIONS_AVAILABLE);
  if not Result then
    MsgBox(
      'This CPU does not support the AVX + SSSE3 baseline required by ' +
      'Sakura Input (Intel Sandy Bridge / AMD Bulldozer, 2011, or later). ' +
      'Installing anyway would let the text service crash every application ' +
      'that loads it instead of failing here, cleanly, before anything is copied.',
      mbCriticalError, MB_OK);
end;

function RegToolPath(): String;
begin
  Result := ExpandConstant('{app}\sakura_regtool.exe');
end;

procedure CleanupObsoletePayload();
var
  ResultCode: Integer;
  Launched: Boolean;
begin
  // Use the same guarded implementation as the SYSTEM logon task. It resolves
  // the active generation from COM registration, requires that generation to
  // be a direct child of a non-reparse-point versions directory, ignores
  // unrecognized entries, and treats mapped DLLs as a retryable "kept" state.
  // Keeping this best effort is deliberate: registration has already switched
  // to the complete new payload, so aborting here could leave an external COM
  // registration change pointing at files that Inno rolls back.
  Launched := Exec(RegToolPath(), '--cleanup-payloads', ExpandConstant('{app}'),
    SW_HIDE, ewWaitUntilTerminated, ResultCode);
  if Launched and (ResultCode = 0) then
    Log('completed guarded Sakura Input payload cleanup')
  else
    Log('guarded payload cleanup was deferred; the SYSTEM logon task will retry');
end;

// Check executes the declarative [Run] command once and owns failure.
// Verify both files before switching either registry view, even on repair
// if a loaded DLL caused a copy to be skipped.
function RegisterActivePayload(): Boolean;
var
  ResultCode: Integer;
  Launched: Boolean;
  NativeDll, Wow64Dll, Parameters: String;
begin
  VerifyNeuralPayloadOrAbort();
  NativeDll := ExpandConstant('{#AppVersionedDir}\sakura_tsf.dll');
  Wow64Dll := ExpandConstant('{#AppVersionedDir}\sakura_tsf_x86.dll');
  if (not FileExists(NativeDll)) or (not FileExists(Wow64Dll)) or
     (CompareText(GetSHA256OfFile(NativeDll), '{#NativeTsfSha256}') <> 0) or
     (CompareText(GetSHA256OfFile(Wow64Dll), '{#Wow64TsfSha256}') <> 0) then
  begin
    SuppressibleMsgBox(
      'Sakura Input could not verify both text service DLLs. ' +
      'The existing registration was left unchanged.',
      mbCriticalError, MB_OK, IDOK);
    Abort;
  end;
  Parameters := '--register --dll "' + NativeDll + '" --wow64-dll "' + Wow64Dll + '"';
  Launched := Exec(RegToolPath(), Parameters, ExpandConstant('{app}'), SW_HIDE,
    ewWaitUntilTerminated, ResultCode);
  if (not Launched) or (ResultCode <> 0) then
  begin
    SuppressibleMsgBox(
      'Sakura Input could not activate the new text service version ' +
      ExpandConstant('{#AppProductVersion}') +
      '. Installation has stopped before the previous registration was ' +
      'discarded. Check the installer log and try again.',
      mbCriticalError, MB_OK, IDOK);
    Abort;
  end;
  CleanupObsoletePayload();
  // The command was already executed above; prevent [Run] from executing it
  // a second time after Check returns.
  Result := False;
end;

function InstallCleanupTaskOrAbort(): Boolean;
var
  ResultCode: Integer;
  Launched: Boolean;
begin
  Launched := Exec(RegToolPath(), '--install-cleanup-task',
    ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode);
  if (not Launched) or (ResultCode <> 0) then
  begin
    SuppressibleMsgBox(
      'Sakura Input could not install its automatic payload cleanup task. ' +
      'Installation has stopped so future updates do not accumulate locked ' +
      'payload generations without a retry path.',
      mbCriticalError, MB_OK, IDOK);
    Abort;
  end;
  Log('installed and read-back verified Sakura Input payload cleanup task');
  Result := False;
end;

function RestoreCleanupTask(): Boolean;
var
  ResultCode: Integer;
  Launched: Boolean;
begin
  Launched := Exec(RegToolPath(), '--install-cleanup-task',
    ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Result := Launched and (ResultCode = 0);
  if Result then
    Log('restored Sakura Input payload cleanup task after aborted uninstall')
  else
    Log('could not restore Sakura Input payload cleanup task after aborted uninstall');
end;

// Performs the irreversible uninstall boundary while every installed binary
// still exists. Each branch reaches an explicit terminal state: success permits
// normal file removal, and every failure restores the maintenance retry when
// possible before Abort prevents file removal.
procedure TeardownRegistrationOrAbort();
var
  ResultCode: Integer;
  Launched: Boolean;
  CleanupRestored: Boolean;
  FailureText: String;
begin
  if UninstallTeardownState = UNINSTALL_TEARDOWN_COMPLETE then
    exit;
  if UninstallTeardownState <> UNINSTALL_TEARDOWN_NOT_STARTED then
  begin
    UninstallTeardownState := UNINSTALL_TEARDOWN_FAILED;
    SuppressibleMsgBox(
      'Sakura Input detected an incomplete uninstall teardown. No program ' +
      'files were removed. Run Uninstall again from an elevated account.',
      mbCriticalError, MB_OK, IDOK);
    Abort;
  end;

  UninstallTeardownState := UNINSTALL_TEARDOWN_RUNNING;
  if not FileExists(RegToolPath()) then
  begin
    UninstallTeardownState := UNINSTALL_TEARDOWN_FAILED;
    SuppressibleMsgBox(
      'Sakura Input cannot safely unregister because sakura_regtool.exe is ' +
      'missing. No additional program files were removed. Repair or reinstall ' +
      'Sakura Input, then run Uninstall again.',
      mbCriticalError, MB_OK, IDOK);
    Abort;
  end;

  Launched := Exec(RegToolPath(), '--remove-cleanup-task',
    ExpandConstant('{app}'), SW_HIDE, ewWaitUntilTerminated, ResultCode);
  if (not Launched) or (ResultCode <> 0) then
  begin
    CleanupRestored := RestoreCleanupTask();
    UninstallTeardownState := UNINSTALL_TEARDOWN_FAILED;
    FailureText :=
      'Sakura Input could not remove its automatic payload cleanup task. ' +
      'Uninstallation stopped before text-service registration or program ' +
      'files were removed.';
    if not CleanupRestored then
      FailureText := FailureText +
        ' The maintenance task also could not be restored; reinstall Sakura ' +
        'Input before retrying Uninstall.';
    SuppressibleMsgBox(FailureText, mbCriticalError, MB_OK, IDOK);
    Abort;
  end;
  Log('removed Sakura Input payload cleanup task for uninstall');

  Launched := Exec(RegToolPath(), '--unregister', ExpandConstant('{app}'),
    SW_HIDE, ewWaitUntilTerminated, ResultCode);
  if (not Launched) or (ResultCode <> 0) then
  begin
    CleanupRestored := RestoreCleanupTask();
    UninstallTeardownState := UNINSTALL_TEARDOWN_FAILED;
    // SuppressibleMsgBox, not MsgBox: a silent uninstall (/SUPPRESSMSGBOXES,
    // DESIGN 12.4) must never block on a dialog nobody is there to click.
    // Under that flag this returns immediately with the default answer
    // instead of hanging the uninstaller forever.
    FailureText :=
      'Sakura Input could not remove its text service registration ' +
      '(sakura_regtool.exe --unregister failed). Uninstall has stopped ' +
      'here on purpose: deleting the program files now would leave ' +
      'Windows pointing at a text service whose files no longer exist, ' +
      'which breaks typing in every application until it is fixed by ' +
      'hand. Run sakura_regtool.exe --unregister from an elevated ' +
      'command prompt, then try Uninstall again.';
    if not CleanupRestored then
      FailureText := FailureText +
        ' The payload cleanup task could not be restored either; reinstall ' +
        'Sakura Input before retrying Uninstall.';
    SuppressibleMsgBox(FailureText, mbCriticalError, MB_OK, IDOK);
    // Stops the uninstall outright -- rolling back is not the point here
    // (nothing has been removed yet); refusing to go any further is.
    Abort;
  end;
  Log('removed Sakura Input text service registration for uninstall');
  UninstallTeardownState := UNINSTALL_TEARDOWN_COMPLETE;
end;

// Runs before any file in [Files] is copied, on both a fresh install and an
// upgrade. Stopping the old engine makes the process hand-off deterministic;
// it is not used to make a loaded TSF DLL overwriteable because the new DLL is
// in a different directory. Both scheduled tasks deliberately remain
// registered throughout an upgrade: their stable root action paths stay valid,
// and preserving them ensures a canceled or failed installer cannot remove
// either normal startup or the next-logon payload-cleanup retry. A fresh install
// has no previous regtool.exe to call yet, which is not an error.
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
  ExistingRegTool: String;
begin
  { Issue #360 (A1): the same location restriction enforced on the directory
    page must run here as well. Inno skips the directory page when a previous
    install exists (DisableDirPage=auto) and on silent installs driven by
    /DIR=, so a custom-folder upgrade -- or a silent install -- would
    otherwise never see the guard. This must precede the Exec below: the
    existing sakura_regtool.exe in an unsafe location is itself replaceable
    by a standard user, and running it elevated would hand them escalation.
    Returning a non-empty string stops Setup before anything is changed;
    the message tells the user to uninstall and reinstall into Program
    Files, which is the only supported way off a custom location. }
  if not InstallDirIsSafe(ExpandConstant('{app}')) then
  begin
    Result := ExpandConstant('{cm:UnsafeInstallLocation}');
    exit;
  end;
  Result := '';
  ExistingRegTool := RegToolPath();
  if FileExists(ExistingRegTool) then
  begin
    // A failure to stop is not fatal to the upgrade: the new version is
    // side-by-side and can be copied even while the old engine is alive.
    // Recorded in /LOG rather than acted on further; the old process will keep
    // using its already-selected version until it exits.
    Exec(ExistingRegTool, '--stop', ExpandConstant('{app}'), SW_HIDE,
      ewWaitUntilTerminated, ResultCode);
  end;
end;

// DESIGN 12.2: user data under %LOCALAPPDATA% is kept by default and
// removed only on explicit opt-in. /PURGE=1 is that opt-in for v0; a
// checkbox on the uninstall page is future work, since Inno's uninstall
// wizard does not host custom pages as readily as the install wizard does,
// and the command-line switch alone already satisfies 12.4's "opt-in, not
// automatic" requirement.
function ShouldPurgeUserData(): Boolean;
begin
  Result := CompareText(ExpandConstant('{param:PURGE|0}'), '1') = 0;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    TeardownRegistrationOrAbort();

  // Runs after Setup's own file and registry removal (usPostUninstall),
  // not interleaved with [UninstallRun]: a purge failure here must never
  // be mistaken for the registration teardown above having failed, and
  // user data cleanup is independent of both steps.
  if (CurUninstallStep = usPostUninstall) and ShouldPurgeUserData() then
    DelTree(ExpandConstant('{localappdata}\SakuraInput'), True, True, True);
end;
