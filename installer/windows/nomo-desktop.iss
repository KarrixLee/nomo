; Nomo Desktop's Windows installer (NOM-341), built with Inno Setup 6 (preinstalled on GitHub's Windows runners) by
; tools/build-windows-installer.sh in release-build.yml's windows job. A thin wrapper: the engine does the file work.
;
; - Install: the two programs are unpacked into Setup's own temp folder, never into the install folder, and the
;   engine runs from there with a plain argv (`setup --desktop-only --json --sha256 <engine>,<companion>`). It copies
;   both into %LOCALAPPDATA%\Programs\Nomo Desktop and checks each copy there against the hash baked in below; it
;   starts nothing. Inno then writes its own files (below), and only then does the installed engine start Nomo
;   Desktop (`setup --desktop-only --start-only --json`), which owns the Run value and the first launch: its first
;   launch reads {app}\plugin, so that must be complete first. Over a running copy (an upgrade) the engine renames
;   the running programs aside, the old Nomo Desktop runs on until the new one starts and asks it to stop
;   (`companion.stop`): the path never changes, so the tray icon's identity and the user's Run value survive. One
;   install path for this installer and `npx nomo-ai` alike (`desktop::install`).
; - Inno itself adds only the Start-menu shortcut, its uninstaller, the Settings > Apps entry, and {app}\plugin: the
;   plugin as git has it, without bin/ (the same as the Mac app's Resources/plugin), which Nomo Desktop's first launch
;   fills ~/.nomo from (`nomo setup --from`). It never holds a program and no hook names it.
; - Uninstall: a copy of the installed engine (the installed one cannot delete its own running file) runs
;   `setup uninstall --desktop-only --json`: Nomo Desktop and the helper stopped, the Run value and the engine's files
;   removed. Then Inno removes the plugin copy, the shortcut, its entry and the folder. The pairing and the state
;   folder stay.
; - No shell, ever: Exec and ExecAndCaptureOutput start the program by its path (CreateProcess). Bitdefender's
;   behaviour engine flagged nomo.exe at the end of a PowerShell -> cmd chain on the owner's PC (NOM-331).
; - Per user, never elevated (PrivilegesRequired=lowest): Nomo Desktop and the helper must run as the user.
; - Unsigned for now (NOM-329). With the NOM-324 certificate, SignTool= signs Setup and its uninstaller here.

#if VER < EncodeVer(6, 3, 0)
  #error Inno Setup 6.3 or newer is needed (ExecAndCaptureOutput)
#endif
#pragma message "Inno Setup " + DecodeVer(VER)

#ifndef AppVersion
  #error Pass /DAppVersion=<plugin version>
#endif
#ifndef EngineExe
  #error Pass /DEngineExe=<path of nomo-windows-x86_64.exe>
#endif
#ifndef DesktopExe
  #error Pass /DDesktopExe=<path of nomo-desktop-windows-x86_64.exe>
#endif
#ifndef EngineSha
  #error Pass /DEngineSha=<SHA-256 of the engine>
#endif
#ifndef PluginDir
  #error Pass /DPluginDir=<the plugin folder as git has it, without bin>
#endif
#ifndef DesktopSha
  #error Pass /DDesktopSha=<SHA-256 of Nomo Desktop>
#endif
#define EngineName ExtractFileName(EngineExe)
#define DesktopName ExtractFileName(DesktopExe)

[Setup]
; Never change: Windows finds an earlier install (to upgrade or uninstall) by it.
AppId={{196F6724-26C9-41A1-B2BF-2D8268353018}
AppName=Nomo Desktop
AppVersion={#AppVersion}
AppVerName=Nomo Desktop {#AppVersion}
AppPublisher=Nomo
AppPublisherURL=https://nomo.gg
AppSupportURL=https://docs.nomo.gg
VersionInfoVersion={#AppVersion}
VersionInfoDescription=Nomo Desktop Setup
; The engine's own install folder (desktop::ids::WINDOWS_INSTALL_DIR); nobody picks another.
DefaultDirName={localappdata}\Programs\Nomo Desktop
UsePreviousAppDir=no
DisableDirPage=yes
DisableProgramGroupPage=yes
; The Ready page stays: it says what opening Nomo Desktop does before anything is installed.
DisableReadyPage=no
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
; The engine stops and replaces what runs; Restart Manager must not close anything.
CloseApplications=no
RestartApplications=no
SetupIconFile=..\..\engine\src\bin\nomo-desktop\glyphs\app-icon.ico
UninstallDisplayIcon={app}\nomo-desktop.exe
UninstallDisplayName=Nomo Desktop
WizardStyle=modern
Compression=lzma2/ultra64
SolidCompression=yes
OutputBaseFilename=Nomo-Desktop-Setup-{#AppVersion}

[Files]
; Unpacked only on demand, into Setup's temp folder (PrepareToInstall), for the engine to install.
Source: "{#EngineExe}"; Flags: dontcopy
Source: "{#DesktopExe}"; Flags: dontcopy
; The plugin copy for first launch; Inno installs and uninstalls it.
Source: "{#PluginDir}\*"; DestDir: "{app}\plugin"; Flags: ignoreversion recursesubdirs createallsubdirs

[InstallDelete]
; Each install brings the whole plugin copy: nothing of an older version's stays behind.
Type: filesandordirs; Name: "{app}\plugin"

[Dirs]
; The engine makes the folder before Inno does, so Inno would not remove it at uninstall: removed when empty.
Name: "{app}"; Flags: uninsalwaysuninstall

[Icons]
Name: "{autoprograms}\Nomo Desktop"; Filename: "{app}\nomo-desktop.exe"

[Messages]
; The disclosure (NOM-341 slice 4) before anything is installed: Setup starts Nomo Desktop at the end, and its first
; launch sets up the coding agents it finds.
ReadyLabel1=Setup is ready to install Nomo Desktop on this computer.
ReadyLabel2a=When it starts, Nomo Desktop sets itself up for the coding agents it finds. Click Install to continue.
ReadyLabel2b=When it starts, Nomo Desktop sets itself up for the coding agents it finds. Click Install to continue.
FinishedLabelNoIcons=Nomo Desktop is installed and running. Its icon is in the notification area by the clock (click ^ if you don't see it).
FinishedLabel=Nomo Desktop is installed and running. Its icon is in the notification area by the clock (click ^ if you don't see it).

[Code]
var
  // Set when the post-install start failed: the Finished page then says so instead of "installed and running".
  StartFailed: Boolean;

// What the engine said, logged (Setup's /LOG file) and returned for the user: stderr from its "nomo-ai:" line on
// (the line naming the failure, then the reason), else the exit code.
function Explain(const Output: TExecOutput; Code: Integer): String;
var
  I: Integer;
  From: Boolean;
begin
  Result := '';
  From := False;
  for I := 0 to GetArrayLength(Output.StdOut) - 1 do
    Log('nomo: ' + Output.StdOut[I]);
  for I := 0 to GetArrayLength(Output.StdErr) - 1 do begin
    Log('nomo: ' + Output.StdErr[I]);
    if Pos('nomo-ai:', Output.StdErr[I]) = 1 then
      From := True;
    if From then
      Result := Result + Trim(Output.StdErr[I]) + #13#10;
  end;
  if Result = '' then
    Result := 'nomo.exe exited with code ' + IntToStr(Code) + '.';
end;

// Run the engine `Exe` with `Params`, in its own folder, no window, no shell. False with the reason in `Why`.
function RunEngine(const Exe, Params: String; var Why: String): Boolean;
var
  Code: Integer;
  Output: TExecOutput;
begin
  Result := False;
  Log('running ' + Exe + ' ' + Params);
  if not ExecAndCaptureOutput(Exe, Params, ExtractFileDir(Exe), SW_HIDE, ewWaitUntilTerminated, Code, Output) then
    Why := 'nomo.exe could not be started: ' + SysErrorMessage(Code)
  else if Code <> 0 then
    Why := Explain(Output, Code)
  else begin
    Why := Explain(Output, Code);
    Result := True;
  end;
end;

// Before Inno writes anything: the engine installs the programs (and starts nothing). A failure stops Setup here,
// with the reason, before the shortcut or the Settings > Apps entry exist (silent Setup then exits with code 7).
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Why, Want: String;
begin
  Result := '';
  // The engine installs into this folder whatever Setup was told, so /DIR= elsewhere would split Inno's files
  // (shortcut target, uninstaller) from the programs: refused.
  Want := ExpandConstant('{localappdata}\Programs\Nomo Desktop');
  if CompareText(RemoveBackslashUnlessRoot(ExpandConstant('{app}')), Want) <> 0 then begin
    Result := 'Nomo Desktop installs only into ' + Want + '. Run the installer again without /DIR.';
    Exit;
  end;
  ExtractTemporaryFile('{#EngineName}');
  ExtractTemporaryFile('{#DesktopName}');
  if not RunEngine(ExpandConstant('{tmp}\{#EngineName}'),
      'setup --desktop-only --json --sha256 {#EngineSha},{#DesktopSha}', Why) then
    Result := 'Nomo Desktop could not be installed.' + #13#10#13#10 + Why;
end;

// After every file is in place (the plugin copy included): the installed engine starts Nomo Desktop. The install
// stands either way; a failure is logged and said, and opening Nomo Desktop from Start starts it.
procedure CurStepChanged(CurStep: TSetupStep);
var
  Why: String;
begin
  if CurStep <> ssPostInstall then
    Exit;
  Log('files in place; starting Nomo Desktop');
  if RunEngine(ExpandConstant('{app}\nomo.exe'), 'setup --desktop-only --start-only --json', Why) then
    Exit;
  Log('Nomo Desktop did not start: ' + Why);
  StartFailed := True;
  if not WizardSilent then
    MsgBox('Nomo Desktop is installed but could not be started. Open it from the Start menu.' + #13#10#13#10 + Why,
      mbError, MB_OK);
end;

// The Finished page says what is true: installed, but not running, when the start failed.
procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpFinished) and StartFailed then
    WizardForm.FinishedLabel.Caption := 'Nomo Desktop is installed. Open it from the Start menu.';
end;

// Before Inno removes its own files: the engine takes Nomo out. A failure (Nomo Desktop would not stop) aborts the
// uninstall with everything still in place, so the user can try again.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Engine, TempEngine, Why: String;
begin
  if CurUninstallStep <> usUninstall then
    Exit;
  Engine := ExpandConstant('{app}\nomo.exe');
  // Taken out already (`npx nomo-ai uninstall`): only Inno's own files and entries are left.
  if not FileExists(Engine) then
    Exit;
  TempEngine := ExpandConstant('{tmp}\nomo.exe');
  if not CopyFile(Engine, TempEngine, False) then
    Why := 'could not copy ' + Engine + ' to ' + TempEngine + '.'
  else if RunEngine(TempEngine, 'setup uninstall --desktop-only --json', Why) then
    Exit;
  Log('uninstall stopped: ' + Why);
  if not UninstallSilent then
    MsgBox('Nomo Desktop could not be removed.' + #13#10#13#10 + Why, mbError, MB_OK);
  Abort;
end;
