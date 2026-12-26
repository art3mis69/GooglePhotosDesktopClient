; Inno Setup 6.3+ script for Google Photos Desktop Client
; Build with: ISCC.exe /DAppVersion=0.1.0 /DArch=x64 /DSourceDir="C:\path\to\dist\Windows" packaging\windows\installer.iss

#ifndef AppVersion
  #define AppVersion "0.1.0"
#endif
#ifndef Arch
  #define Arch "x64"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\windows-x64\Google Photos Desktop Client"
#endif

#if Arch == "arm64"
  #define ArchMode "arm64"
#else
  #define ArchMode "x64compatible"
#endif

[Setup]
AppId={{8C4F5B52-6E0A-4B7D-9D3F-2A7A9C6E4F11}
AppName=Google Photos Desktop Client
AppVersion={#AppVersion}
AppVerName=Google Photos Desktop Client {#AppVersion}
AppPublisher=Google Photos Desktop Client contributors
DefaultDirName={autopf}\Google Photos Desktop Client
DefaultGroupName=Google Photos Desktop Client
DisableProgramGroupPage=yes
OutputDir=..\..\dist
OutputBaseFilename=google-photos-desktop-client-{#AppVersion}-windows-{#Arch}-setup
SetupIconFile=..\icon.ico
UninstallDisplayIcon={app}\GooglePhotosDesktopClient.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed={#ArchMode}
ArchitecturesInstallIn64BitMode={#ArchMode}
PrivilegesRequired=admin
VersionInfoVersion={#AppVersion}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked
Name: "addtopath"; Description: "Add install folder to PATH (runs GooglePhotosDesktopClient from a terminal)"; GroupDescription: "Command line:"; Flags: checkedonce

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Excludes: "portable.txt"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Google Photos Desktop Client"; Filename: "{app}\GooglePhotosDesktopClient.exe"
Name: "{autodesktop}\Google Photos Desktop Client"; Filename: "{app}\GooglePhotosDesktopClient.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\GooglePhotosDesktopClient.exe"; Description: "Launch Google Photos Desktop Client"; Flags: nowait postinstall skipifsilent runasoriginaluser

[Code]
procedure AddInstallDirToUserPath();
var
  OldPath, NewPath, AppDir: string;
begin
  AppDir := ExpandConstant('{app}');
  if RegQueryStringValue(HKCU, 'Environment', 'Path', OldPath) then
  begin
    if Pos(LowerCase(AppDir), LowerCase(OldPath)) = 0 then
    begin
      if (Length(OldPath) > 0) and (OldPath[Length(OldPath)] <> ';') then
        NewPath := OldPath + ';' + AppDir
      else
        NewPath := OldPath + AppDir;
      RegWriteExpandStringValue(HKCU, 'Environment', 'Path', NewPath);
    end;
  end
  else
    RegWriteExpandStringValue(HKCU, 'Environment', 'Path', AppDir);
end;

procedure RemoveInstallDirFromUserPath();
var
  OldPath, NewPath, AppDir, LowerPath: string;
  P: Integer;
begin
  if not RegQueryStringValue(HKCU, 'Environment', 'Path', OldPath) then
    exit;
  AppDir := ExpandConstant('{app}');
  NewPath := OldPath;
  LowerPath := LowerCase(NewPath);
  P := Pos(';' + LowerCase(AppDir) + ';', LowerPath);
  if P > 0 then
    Delete(NewPath, P, Length(AppDir) + 1)
  else if Pos(LowerCase(AppDir) + ';', LowerPath) = 1 then
    Delete(NewPath, 1, Length(AppDir) + 1)
  else if Pos(';' + LowerCase(AppDir), LowerPath) = Length(NewPath) - Length(AppDir) then
    Delete(NewPath, Length(NewPath) - Length(AppDir), Length(AppDir) + 1)
  else if LowerCase(NewPath) = LowerCase(AppDir) then
    NewPath := '';
  if NewPath <> OldPath then
    RegWriteExpandStringValue(HKCU, 'Environment', 'Path', NewPath);
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    AddInstallDirToUserPath();
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    RemoveInstallDirFromUserPath();
end;
