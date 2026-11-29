#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif

#define AppName "Chromee"
#define AppExe "{#SourcePath}\..\..\target\release\chromee.exe"

[Setup]
AppId={{61A52DEB-F707-4EAE-B14B-13D1831CFB45}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Chromee
DefaultDirName={localappdata}\Programs\Chromee
DefaultGroupName=Chromee
UninstallDisplayIcon={app}\chromee.exe
OutputDir={#SourcePath}\..\..\dist
OutputBaseFilename=Chromee-Setup
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
PrivilegesRequired=lowest
WizardStyle=modern
Compression=lzma2
SolidCompression=yes

[Files]
Source: "{#AppExe}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Chromee"; Filename: "{app}\chromee.exe"
Name: "{autodesktop}\Chromee"; Filename: "{app}\chromee.exe"; Tasks: desktopicon

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional icons:"

[Run]
Filename: "{app}\chromee.exe"; Description: "Launch Chromee"; Flags: postinstall nowait skipifsilent
