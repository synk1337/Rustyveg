; Windows installer of Rustyveg (Inno Setup 6), built by packaging/package.ps1:
;   ISCC /DVersion=0.1.0 /DNumericVersion=0.1.0.0 /DSourceDir=... /DOutputDir=... rustyveg.iss
;
; Per-user install, no administrator rights (%LOCALAPPDATA%\Programs\Rustyveg).
; The editor's automatic update runs this same installer silently:
;   Rustyveg-x.y.z-setup.exe /VERYSILENT /SUPPRESSMSGBOXES /NORESTART /SP- [/OUVRIR=project.rveg]
; then the editor starts again, on the project given by /OUVRIR.
;
; The installer speaks the 12 languages of Rustyveg when Inno Setup ships their messages
; (a language whose .isl file is missing is left out instead of failing the build).
; Simplified Chinese is only an unofficial translation of Inno Setup: a copy of it is kept in
; languages\ChineseSimplified.isl (from jrsoftware/issrc, tag is-6_7_1, Files/Languages/Unofficial).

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
AppPublisher=The Rustyveg contributors
AppPublisherURL={#Repo}
AppSupportURL={#Repo}/issues
AppUpdatesURL={#Repo}/releases
VersionInfoVersion={#NumericVersion}
VersionInfoProductName=Rustyveg
VersionInfoDescription=Rustyveg installer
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
; English first: the language used when Windows' language is not one of these.
Name: "en"; MessagesFile: "compiler:Default.isl"
#if FileExists(AddBackslash(CompilerPath) + "Languages\French.isl")
Name: "fr"; MessagesFile: "compiler:Languages\French.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Spanish.isl")
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\BrazilianPortuguese.isl")
Name: "ptbr"; MessagesFile: "compiler:Languages\BrazilianPortuguese.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\German.isl")
Name: "de"; MessagesFile: "compiler:Languages\German.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Italian.isl")
Name: "it"; MessagesFile: "compiler:Languages\Italian.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Polish.isl")
Name: "pl"; MessagesFile: "compiler:Languages\Polish.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Turkish.isl")
Name: "tr"; MessagesFile: "compiler:Languages\Turkish.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Russian.isl")
Name: "ru"; MessagesFile: "compiler:Languages\Russian.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Japanese.isl")
Name: "ja"; MessagesFile: "compiler:Languages\Japanese.isl"
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Korean.isl")
Name: "ko"; MessagesFile: "compiler:Languages\Korean.isl"
#endif
Name: "zhcn"; MessagesFile: "languages\ChineseSimplified.isl"

[CustomMessages]
en.Associate=Open .rveg projects with Rustyveg
en.ProjectType=Rustyveg project
en.FfmpegTask=Install FFmpeg with winget (needed to import and export videos)
en.InstallingFfmpeg=Installing FFmpeg…
#if FileExists(AddBackslash(CompilerPath) + "Languages\French.isl")
fr.Associate=Ouvrir les projets .rveg avec Rustyveg
fr.ProjectType=Projet Rustyveg
fr.FfmpegTask=Installer FFmpeg avec winget (nécessaire pour importer et exporter vos vidéos)
fr.InstallingFfmpeg=Installation de FFmpeg…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Spanish.isl")
es.Associate=Abrir los proyectos .rveg con Rustyveg
es.ProjectType=Proyecto de Rustyveg
es.FfmpegTask=Instalar FFmpeg con winget (necesario para importar y exportar vídeos)
es.InstallingFfmpeg=Instalando FFmpeg…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\BrazilianPortuguese.isl")
ptbr.Associate=Abrir os projetos .rveg com o Rustyveg
ptbr.ProjectType=Projeto do Rustyveg
ptbr.FfmpegTask=Instalar o FFmpeg com o winget (necessário para importar e exportar vídeos)
ptbr.InstallingFfmpeg=Instalando o FFmpeg…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\German.isl")
de.Associate=.rveg-Projekte mit Rustyveg öffnen
de.ProjectType=Rustyveg-Projekt
de.FfmpegTask=FFmpeg mit winget installieren (zum Importieren und Exportieren von Videos nötig)
de.InstallingFfmpeg=FFmpeg wird installiert…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Italian.isl")
it.Associate=Apri i progetti .rveg con Rustyveg
it.ProjectType=Progetto Rustyveg
it.FfmpegTask=Installa FFmpeg con winget (necessario per importare ed esportare i video)
it.InstallingFfmpeg=Installazione di FFmpeg…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Polish.isl")
pl.Associate=Otwieraj projekty .rveg w programie Rustyveg
pl.ProjectType=Projekt Rustyveg
pl.FfmpegTask=Zainstaluj FFmpeg za pomocą winget (potrzebny do importu i eksportu filmów)
pl.InstallingFfmpeg=Instalowanie FFmpeg…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Turkish.isl")
tr.Associate=.rveg projelerini Rustyveg ile aç
tr.ProjectType=Rustyveg projesi
tr.FfmpegTask=FFmpeg'i winget ile yükle (videoları içe ve dışa aktarmak için gerekli)
tr.InstallingFfmpeg=FFmpeg yükleniyor…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Russian.isl")
ru.Associate=Открывать проекты .rveg в Rustyveg
ru.ProjectType=Проект Rustyveg
ru.FfmpegTask=Установить FFmpeg через winget (нужен для импорта и экспорта видео)
ru.InstallingFfmpeg=Установка FFmpeg…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Japanese.isl")
ja.Associate=.rveg プロジェクトを Rustyveg で開く
ja.ProjectType=Rustyveg プロジェクト
ja.FfmpegTask=winget で FFmpeg をインストール（動画の読み込みと書き出しに必要）
ja.InstallingFfmpeg=FFmpeg をインストールしています…
#endif
#if FileExists(AddBackslash(CompilerPath) + "Languages\Korean.isl")
ko.Associate=.rveg 프로젝트를 Rustyveg로 열기
ko.ProjectType=Rustyveg 프로젝트
ko.FfmpegTask=winget으로 FFmpeg 설치 (동영상 가져오기 및 내보내기에 필요)
ko.InstallingFfmpeg=FFmpeg 설치 중…
#endif
zhcn.Associate=使用 Rustyveg 打开 .rveg 项目
zhcn.ProjectType=Rustyveg 项目
zhcn.FfmpegTask=使用 winget 安装 FFmpeg（导入和导出视频所需）
zhcn.InstallingFfmpeg=正在安装 FFmpeg…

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
{ FFmpeg is offered only if it is missing, and never during a silent update. }
function NeedFfmpeg: Boolean;
begin
  Result := (FileSearch('ffmpeg.exe', GetEnv('PATH')) = '') and (not WizardSilent);
end;

{ Project to reopen after an update (/OUVRIR=path). }
function HasProject: Boolean;
begin
  Result := ExpandConstant('{param:OUVRIR}') <> '';
end;

function NoProject: Boolean;
begin
  Result := not HasProject;
end;

{ /LANCER=0: do not start the editor at the end (automated tests). }
function Launch: Boolean;
begin
  Result := ExpandConstant('{param:LANCER|1}') <> '0';
end;
