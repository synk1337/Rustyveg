; Installeur Windows de Rustyveg (Inno Setup 6), construit par packaging/package.ps1 :
;   ISCC /DVersion=0.1.0 /DNumericVersion=0.1.0.0 /DSourceDir=... /DOutputDir=... rustyveg.iss
;
; Installation par utilisateur, sans droits d'administrateur (%LOCALAPPDATA%\Programs\Rustyveg).
; La mise à jour automatique de l'éditeur lance ce même installeur en silence :
;   Rustyveg-x.y.z-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- [/OUVRIR=projet.rveg]
; puis l'éditeur est relancé, sur le projet donné par /OUVRIR.

#ifndef Version
  #define Version "0.0.0"
#endif
#ifndef NumericVersion
  #define NumericVersion "0.0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\target\paquet\Rustyveg"
#endif
#ifndef OutputDir
  #define OutputDir "..\target\paquet"
#endif

#define Repo "https://github.com/synk1337/Rustyveg"

[Setup]
AppId={{6E0B7C1F-3A9D-4F52-8C47-2D1E9B5A7F30}
AppName=Rustyveg
AppVersion={#Version}
AppVerName=Rustyveg {#Version}
AppPublisher=Les contributeurs de Rustyveg
AppPublisherURL={#Repo}
AppSupportURL={#Repo}/issues
AppUpdatesURL={#Repo}/releases
VersionInfoVersion={#NumericVersion}
VersionInfoProductName=Rustyveg
VersionInfoDescription=Installeur de Rustyveg
DefaultDirName={autopf}\Rustyveg
DefaultGroupName=Rustyveg
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir={#OutputDir}
OutputBaseFilename=Rustyveg-{#Version}-setup
SetupIconFile=rustyveg.ico
UninstallDisplayIcon={app}\rustyveg.exe
UninstallDisplayName=Rustyveg
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[CustomMessages]
fr.Associate=Ouvrir les projets .rveg avec Rustyveg
en.Associate=Open .rveg projects with Rustyveg
fr.ProjectType=Projet Rustyveg
en.ProjectType=Rustyveg project
fr.FfmpegTask=Installer FFmpeg avec winget (nécessaire pour importer et exporter vos vidéos)
en.FfmpegTask=Install FFmpeg with winget (needed to import and export videos)
fr.InstallingFfmpeg=Installation de FFmpeg…
en.InstallingFfmpeg=Installing FFmpeg…

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked
Name: "associer"; Description: "{cm:Associate}"
Name: "ffmpeg"; Description: "{cm:FfmpegTask}"; Check: NeedFfmpeg

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Rustyveg"; Filename: "{app}\rustyveg.exe"
Name: "{autodesktop}\Rustyveg"; Filename: "{app}\rustyveg.exe"; Tasks: desktopicon

[Registry]
Root: HKA; Subkey: "Software\Classes\.rveg"; ValueType: string; ValueName: ""; ValueData: "Rustyveg.Projet"; Flags: uninsdeletevalue; Tasks: associer
Root: HKA; Subkey: "Software\Classes\Rustyveg.Projet"; ValueType: string; ValueName: ""; ValueData: "{cm:ProjectType}"; Flags: uninsdeletekey; Tasks: associer
Root: HKA; Subkey: "Software\Classes\Rustyveg.Projet\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\rustyveg.exe,0"; Tasks: associer
Root: HKA; Subkey: "Software\Classes\Rustyveg.Projet\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\rustyveg.exe"" ""%1"""; Tasks: associer

[Run]
Filename: "{localappdata}\Microsoft\WindowsApps\winget.exe"; Parameters: "install --id Gyan.FFmpeg --exact --silent --accept-package-agreements --accept-source-agreements"; StatusMsg: "{cm:InstallingFfmpeg}"; Flags: runhidden waituntilterminated skipifdoesntexist; Tasks: ffmpeg
Filename: "{app}\rustyveg.exe"; Parameters: """{param:OUVRIR}"""; Description: "{cm:LaunchProgram,Rustyveg}"; Flags: nowait postinstall; Check: HasProject and Launch
Filename: "{app}\rustyveg.exe"; Description: "{cm:LaunchProgram,Rustyveg}"; Flags: nowait postinstall; Check: NoProject and Launch

[Code]
{ FFmpeg n'est proposé que s'il manque, et jamais pendant une mise à jour silencieuse. }
function NeedFfmpeg: Boolean;
begin
  Result := (FileSearch('ffmpeg.exe', GetEnv('PATH')) = '') and (not WizardSilent);
end;

{ Projet à rouvrir après une mise à jour (/OUVRIR=chemin). }
function HasProject: Boolean;
begin
  Result := ExpandConstant('{param:OUVRIR}') <> '';
end;

function NoProject: Boolean;
begin
  Result := not HasProject;
end;

{ /LANCER=0 : ne pas lancer l'éditeur à la fin (essais automatiques). }
function Launch: Boolean;
begin
  Result := ExpandConstant('{param:LANCER|1}') <> '0';
end;
