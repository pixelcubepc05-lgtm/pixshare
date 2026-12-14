; PixShare setup (Inno Setup 6). The GitHub release workflow builds it; by hand:
;   iscc /DAppVersion=1.0.0 /DExeFile=dist\PixShare.exe /DOutputDir=dist installer.iss
; Installs for the current user (no admin prompt) so the built-in updater can replace
; PixShare.exe in place. Review pictures in Pictures\PixShare Reviews stay on uninstall.
; The firewall step asks for admin once (UAC): PixShare.exe --firewall opens it to office networks only
; (Private/Domain, office addresses) and blocks it on Public ones. Saying No still installs; the app offers Fix later.

#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif
#ifndef ExeFile
  #define ExeFile "dist\PixShare.exe"
#endif
#ifndef OutputDir
  #define OutputDir "dist"
#endif

[Setup]
AppId={{B7E4A1C2-5D3F-4E8A-9C61-2F7D8E0A4B93}
AppName=PixShare
AppVersion={#AppVersion}
AppPublisher=PixShare
AppPublisherURL=https://github.com/pixelcubepc05-lgtm/pixshare
DefaultDirName={localappdata}\Programs\PixShare
DefaultGroupName=PixShare
DisableProgramGroupPage=yes
DisableDirPage=yes
PrivilegesRequired=lowest
OutputDir={#OutputDir}
OutputBaseFilename=PixShare-Setup
SetupIconFile=pixshare.ico
UninstallDisplayIcon={app}\PixShare.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "Create a &desktop shortcut"; GroupDescription: "Shortcuts:"

[Files]
Source: "{#ExeFile}"; DestDir: "{app}"; DestName: "PixShare.exe"; Flags: ignoreversion

[Icons]
Name: "{group}\PixShare"; Filename: "{app}\PixShare.exe"
Name: "{group}\Uninstall PixShare"; Filename: "{uninstallexe}"
Name: "{userdesktop}\PixShare"; Filename: "{app}\PixShare.exe"; Tasks: desktopicon

[UninstallDelete]
; left behind by the updater's exe swap
Type: files; Name: "{app}\PixShare.old*.exe"

[Run]
Filename: "{app}\PixShare.exe"; Parameters: "--firewall"; Verb: "runas"; StatusMsg: "Setting up Windows Firewall for the office network..."; Flags: shellexec waituntilterminated skipifsilent
Filename: "{app}\PixShare.exe"; Description: "Open PixShare now"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\PixShare.exe"; Parameters: "--firewall-remove"; Verb: "runas"; RunOnceId: "RemoveFirewallRules"; Flags: shellexec waituntilterminated
