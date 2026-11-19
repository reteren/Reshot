; Reshot installer (Inno Setup 6).
;
; Not meant to be compiled by hand, build/build-release.ps1 passes the version and the
; staged payload in:
;   ISCC.exe installer.iss /DAppVersion=1.0.0 /DPayloadDir=..\dist\reshot /DOutputDir=..\dist
;
; The payload is reshot.exe (one executable: the settings window is part of it) and the
; pinned GPL ffmpeg.exe, which must stay next to it.

#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif
#ifndef PayloadDir
  #define PayloadDir "..\dist\reshot"
#endif
#ifndef OutputDir
  #define OutputDir "..\dist"
#endif
; The wizard's info page renders plain text, so it gets the generated .txt rendering of
; THIRD-PARTY-NOTICES.md rather than the Markdown source, which would show raw syntax.
#ifndef NoticeFile
  #define NoticeFile "..\dist\THIRD-PARTY-NOTICES.txt"
#endif

#define AppName      "Reshot"
#define AppPublisher "Reshot contributors"
#define AppUrl       "https://github.com/reteren/reshot"
#define AppExe       "reshot.exe"

[Setup]
AppId={{8B4C4E31-2C4F-4E2E-9C1A-6E0B2E9A7D10}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppUrl}
AppSupportURL={#AppUrl}/issues
AppUpdatesURL={#AppUrl}/releases
VersionInfoVersion={#AppVersion}

; Per-user remains the default. All-users installation places binaries in protected
; Program Files and is required for Reshot's optional administrator startup mode.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
DefaultDirName={autopf}\{#AppName}
; Switching from an old user installation must not reuse its writable directory.
UsePreviousAppDir=no
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
; Keep the wizard short: the confirmation step adds a click and tells the user nothing
; they did not just choose themselves.
DisableReadyPage=yes
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName} {#AppVersion}

; Windows 10 2004 (build 19041) is the floor: Windows.Graphics.Capture needs it.
MinVersion=10.0.19041
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible

OutputDir={#OutputDir}
OutputBaseFilename=reshot-{#AppVersion}-setup
SetupIconFile=..\crates\reshot\assets\reshot.ico
Compression=lzma2/max
SolidCompression=yes
; Reshot's own look, kept light: Inno's built-in dark style on the grey of the app's panels,
; with wizard images drawn from the app's art (build/installer-art/make-art.py makes them).
; hidebevels drops the etched lines the app does not have; includetitlebar has the style draw
; the title bar and border too, instead of the standard Windows frame. The images come in
; several scales so the wizard picks a sharp one at any DPI.
WizardStyle=modern dark hidebevels includetitlebar
WizardBackColor=#4b4b4b
WizardImageBackColor=#3a3a3a
WizardSmallImageBackColor=#4b4b4b
WizardImageFile=installer-art\side-100.png,installer-art\side-125.png,installer-art\side-150.png,installer-art\side-175.png,installer-art\side-200.png,installer-art\side-250.png
WizardSmallImageFile=installer-art\small-100.png,installer-art\small-125.png,installer-art\small-150.png,installer-art\small-175.png,installer-art\small-200.png,installer-art\small-250.png
LicenseFile=..\LICENSE
InfoBeforeFile={#NoticeFile}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "autostart"; Description: "Start Reshot when Windows starts"; GroupDescription: "Startup:"; Check: IsPerUserInstall
Name: "freeprintscreen"; Description: "Let Reshot use the Print Screen key (turns off the Windows snipping shortcut)"; GroupDescription: "Print Screen key:"; Check: IsPerUserInstall

[Files]
; Keep this explicit so the GPL binary is installed beside reshot.exe and tracked for uninstall.
Source: "{#PayloadDir}\ffmpeg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PayloadDir}\*"; DestDir: "{app}"; Excludes: "ffmpeg.exe"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{group}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{group}\{cm:UninstallProgram,{#AppName}}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Registry]
; Reshot manages this key itself from its settings; seeding it here just honours the
; checkbox above. uninsdeletevalue keeps an uninstall from leaving a dead autostart.
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; \
    ValueName: "reshot"; ValueData: """{app}\{#AppExe}"""; Flags: uninsdeletevalue; Tasks: autostart; Check: IsPerUserInstall

; Windows 11 binds Print Screen to the snipping overlay, and that binding is ahead of the
; hotkey Reshot registers, so on a default install the app looks dead on its own default
; hotkey. This is the per-user switch behind Settings > Accessibility > Keyboard > "Use the
; Print screen key to open screen capture"; zero hands the key back to ordinary hotkeys.
; Behind a ticked-by-default task rather than done silently: it is a Windows setting, and
; changing one without saying so is what unwelcome software does. uninsdeletevalue puts the
; Windows default back when Reshot is uninstalled.
Root: HKCU; Subkey: "Control Panel\Keyboard"; ValueType: dword; \
    ValueName: "PrintScreenKeyForSnippingEnabled"; ValueData: 0; \
    Flags: uninsdeletevalue; Tasks: freeprintscreen; Check: IsPerUserInstall

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent runasoriginaluser
; An update started from Reshot runs this installer silently with /RELAUNCH=1; Restart
; Manager closed Reshot for the copy, so it is started again here, as the signed-in user.
Filename: "{app}\{#AppExe}"; Flags: nowait runasoriginaluser; Check: RelaunchRequested

[UninstallRun]
; The app lives in the tray; kill it so its files are not locked during uninstall.
; RunOnceId keeps these from running again on a repeated/partial uninstall.
Filename: "{sys}\taskkill.exe"; Parameters: "/F /IM reshot.exe"; \
    RunOnceId: "KillReshot"; Flags: runhidden skipifdoesntexist

[Code]
function IsPerUserInstall: Boolean;
begin
  Result := not IsAdminInstallMode;
end;

function RelaunchRequested: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;

// Settings and logs live in %AppData%\reshot. Offer to remove them, but never assume:
// people reinstall far more often than they truly leave.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  DataDir: String;
begin
  // A machine uninstall must not touch the administrator's personal profile.
  if (CurUninstallStep = usPostUninstall) and IsPerUserInstall then
  begin
    DataDir := ExpandConstant('{userappdata}\reshot');
    if DirExists(DataDir) then
      if MsgBox('Remove Reshot settings and logs as well?' + #13#10 + DataDir,
                mbConfirmation, MB_YESNO) = IDYES then
        DelTree(DataDir, True, True, True);
  end;
end;
