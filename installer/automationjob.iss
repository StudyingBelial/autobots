#ifndef AppVersion
  #define AppVersion "0.5.0"
#endif

#define AppName "automationjob"
#define AppExeName "automationjob.exe"
#define AppPublisher "StudyingBelial"
#define AppURL "https://github.com/StudyingBelial/automationjob"
#define EnvKey "SYSTEM\CurrentControlSet\Control\Session Manager\Environment"

[Setup]
AppId={{8F3B6C1D-4E2A-4D9B-9C7E-2A5F1B8D6E40}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
AppPublisherURL={#AppURL}
AppSupportURL={#AppURL}/issues
AppUpdatesURL={#AppURL}/releases
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
ChangesEnvironment=yes
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
OutputDir=..\dist
OutputBaseFilename=automationjob-setup-{#AppVersion}-x64
UninstallDisplayIcon={app}\{#AppExeName}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "addtopath"; Description: "Add {#AppName} to the system PATH (recommended for CLI use)"

[Files]
Source: "..\target\release\{#AppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\agents\*"; DestDir: "{app}\agents"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\.agents\skills\*"; DestDir: "{app}\skills"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Run]
Filename: "{cmd}"; Parameters: "/k """"{app}\{#AppExeName}"" setup"""; Description: "Run initial setup ({#AppName} setup)"; Flags: postinstall skipifsilent unchecked

[Code]
function TrimTrailingSlash(const S: string): string;
begin
  Result := Trim(S);
  while (Length(Result) > 1) and ((Result[Length(Result)] = '\') or (Result[Length(Result)] = '/')) do
    Delete(Result, Length(Result), 1);
end;

function PathContainsEntry(const PathValue, Entry: string): Boolean;
var
  Remaining, Item, NormEntry: string;
  SepPos: Integer;
begin
  Result := False;
  NormEntry := Uppercase(TrimTrailingSlash(Entry));
  Remaining := PathValue;

  while Remaining <> '' do
  begin
    SepPos := Pos(';', Remaining);
    if SepPos > 0 then
    begin
      Item := Copy(Remaining, 1, SepPos - 1);
      Delete(Remaining, 1, SepPos);
    end
    else
    begin
      Item := Remaining;
      Remaining := '';
    end;

    Item := Uppercase(TrimTrailingSlash(RemoveQuotes(Trim(Item))));
    if Item = NormEntry then
    begin
      Result := True;
      Exit;
    end;
  end;
end;

procedure EnvAddPath(const DirPath: string);
var
  Paths: string;
begin
  if not RegQueryStringValue(HKLM, '{#EnvKey}', 'Path', Paths) then
    Paths := '';

  if PathContainsEntry(Paths, DirPath) then
    Exit;

  if (Paths <> '') and (Paths[Length(Paths)] <> ';') then
    Paths := Paths + ';';
  Paths := Paths + DirPath;

  if not RegWriteExpandStringValue(HKLM, '{#EnvKey}', 'Path', Paths) then
    Log('Failed to update system PATH with: ' + DirPath);
end;

procedure EnvRemovePath(const DirPath: string);
var
  Paths, Remaining, Item, NewPaths, NormEntry: string;
  SepPos: Integer;
  Changed: Boolean;
begin
  if not RegQueryStringValue(HKLM, '{#EnvKey}', 'Path', Paths) then
    Exit;

  NormEntry := Uppercase(TrimTrailingSlash(DirPath));
  Remaining := Paths;
  NewPaths := '';
  Changed := False;

  while Remaining <> '' do
  begin
    SepPos := Pos(';', Remaining);
    if SepPos > 0 then
    begin
      Item := Copy(Remaining, 1, SepPos - 1);
      Delete(Remaining, 1, SepPos);
    end
    else
    begin
      Item := Remaining;
      Remaining := '';
    end;

    if Uppercase(TrimTrailingSlash(RemoveQuotes(Trim(Item)))) = NormEntry then
    begin
      Changed := True;
      Continue;
    end;

    if Trim(Item) = '' then
      Continue;

    if NewPaths <> '' then
      NewPaths := NewPaths + ';';
    NewPaths := NewPaths + Item;
  end;

  if Changed then
  begin
    if not RegWriteExpandStringValue(HKLM, '{#EnvKey}', 'Path', NewPaths) then
      Log('Failed to remove directory from system PATH: ' + DirPath);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if (CurStep = ssPostInstall) and WizardIsTaskSelected('addtopath') then
    EnvAddPath(ExpandConstant('{app}'));
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
    EnvRemovePath(ExpandConstant('{app}'));
end;
