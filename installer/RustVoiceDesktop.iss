#define AppName "RustVoice Desktop"

[Setup]
AppId={{6EA74CD7-43D2-41F9-B50C-04E6C1BA96B5}
AppName={#AppName}
AppVersion=0.1.1
DefaultDirName={localappdata}\Programs\RustVoice Desktop
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\target\release\installer
OutputBaseFilename=RustVoiceDesktop-Setup-x64
SetupIconFile=..\assets\rustvoice.ico
UninstallDisplayIcon={app}\RustVoiceDesktop.exe
Compression=lzma2/fast
SolidCompression=no
WizardStyle=modern
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked

[Files]
Source: "..\target\release\RustVoiceDesktop.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\python\worker.py"; DestDir: "{app}\python"; Flags: ignoreversion
Source: "..\assets\icons\LICENSE.md"; DestDir: "{app}\licenses"; DestName: "Hugeicons.md"; Flags: ignoreversion

[Icons]
Name: "{group}\RustVoice Desktop"; Filename: "{app}\RustVoiceDesktop.exe"; WorkingDir: "{app}"
Name: "{userdesktop}\RustVoice Desktop"; Filename: "{app}\RustVoiceDesktop.exe"; WorkingDir: "{app}"; Tasks: desktopicon

[Run]
Filename: "{app}\RustVoiceDesktop.exe"; WorkingDir: "{app}"; Description: "Launch RustVoice Desktop"; Flags: nowait postinstall skipifsilent
