#ifndef PackageVersion
  #error PackageVersion must be passed by Build-Installer.ps1
#endif
#ifndef PayloadPath
  #error PayloadPath must be passed by Build-Installer.ps1
#endif
#ifndef DaemonPayloadPath
  #error DaemonPayloadPath must be passed by Build-Installer.ps1
#endif
#ifndef PawnIOSourcePath
  #error PawnIOSourcePath must be passed by Build-Installer.ps1
#endif

#ifdef SetupQA
  #define ProductKey "XiaoXinFanControl-SetupQA"
  #define ProductName "小新风扇控制（安装验收）"
  #define OutputName "XiaoXinFanControl-Setup-QA-x64"
#else
  #define ProductKey "XiaoXinFanControl"
  #define ProductName "小新风扇控制"
  #define OutputName "XiaoXinFanControl-Setup-" + PackageVersion + "-x64"
#endif

[Setup]
AppId={#ProductKey}
AppName={#ProductName}
AppVersion={#PackageVersion}
VersionInfoVersion={#PackageVersion}
VersionInfoDescription={#ProductName} x64 安装程序
SetupArchitecture=x64
ArchitecturesAllowed=x64os
ArchitecturesInstallIn64BitMode=x64os
MinVersion=10.0.17763
PrivilegesRequired=admin
DefaultDirName={commonpf64}\{#ProductKey}
UsePreviousAppDir=no
DefaultGroupName={#ProductName}
DisableDirPage=yes
DisableProgramGroupPage=yes
AllowUNCPath=no
CloseApplications=no
RestartApplications=no
#ifndef SetupQA
AppMutex=Local\XiaoXinFanControl.UI,Global\XiaoXinFanControl_82L5_Controller_v1
#endif
UninstallDisplayIcon={app}\XiaoXinFanControl.exe
SetupIconFile=..\assets\fan-app.ico
OutputDir=..\dist
OutputBaseFilename={#OutputName}
Compression=lzma2
SolidCompression=yes
WizardStyle=modern

[Languages]
Name: "zhcn"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; Flags: unchecked
#ifndef SetupQA
Name: "pawnio"; Description: "从官方来源下载并安装 PawnIO 2.2.0 驱动"; Flags: unchecked; Check: NeedsPawnIO
#endif

[Files]
Source: "{#PayloadPath}"; DestDir: "{app}"; DestName: "XiaoXinFanControl.exe"; Flags: ignoreversion
Source: "{#DaemonPayloadPath}"; DestDir: "{app}"; DestName: "XiaoXinFanControlDaemon.exe"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\THIRD-PARTY.txt"; DestDir: "{app}\assets"; Flags: ignoreversion
Source: "..\assets\LpcIO.COPYING"; DestDir: "{app}\assets"; Flags: ignoreversion
Source: "..\assets\AMDFamily17-NOTICE.txt"; DestDir: "{app}\assets"; Flags: ignoreversion
Source: "{#PawnIOSourcePath}"; DestDir: "{app}\third-party\pawnio"; Flags: ignoreversion
Source: "..\third-party\pawnio\SOURCES.md"; DestDir: "{app}\third-party\pawnio"; Flags: ignoreversion
Source: "..\third-party\rust\*"; DestDir: "{app}\third-party\rust"; Flags: ignoreversion recursesubdirs

[Registry]
Root: HKLM64; Subkey: "SOFTWARE\{#ProductKey}"; ValueType: string; ValueName: "InstallPath"; ValueData: "{app}"; Flags: uninsdeletevalue uninsdeletekeyifempty

[Icons]
Name: "{commonprograms}\{#ProductName}"; Filename: "{app}\XiaoXinFanControl.exe"; WorkingDir: "{app}"
Name: "{commondesktop}\{#ProductName}"; Filename: "{app}\XiaoXinFanControl.exe"; WorkingDir: "{app}"; Tasks: desktopicon

#ifndef SetupQA
[Run]
Filename: "{app}\XiaoXinFanControl.exe"; Description: "打开小新风扇控制"; Flags: nowait postinstall skipifsilent unchecked
#endif

[Code]
const
  AppExe = 'XiaoXinFanControl.exe';
  DaemonExe = 'XiaoXinFanControlDaemon.exe';
  AppMutexNames = 'Local\XiaoXinFanControl.UI,Global\XiaoXinFanControl_82L5_Controller_v1';
  TrayWindowClass = 'XiaoXinFanControl.Tray';
  WM_CLOSE = $0010;
  PawnIOUrl = 'https://github.com/namazso/PawnIO.Setup/releases/download/2.2.0/PawnIO_setup.exe';
  PawnIOHash = '1F519A22E47187F70A1379A48CA604981C4FCF694F4E65B734AAA74A9FBA3032';

var
  PawnIORestartNeeded: Boolean;

function GetFileAttributesW(Path: String): Cardinal;
external 'GetFileAttributesW@kernel32.dll stdcall';

function CompareStringOrdinal(First: String; FirstLength: Integer; Second: String;
  SecondLength: Integer; IgnoreCase: Integer): Integer;
external 'CompareStringOrdinal@kernel32.dll stdcall';

function SamePath(First, Second: String): Boolean;
begin
  Result := CompareStringOrdinal(First, -1, Second, -1, 1) = 2;
end;

function IsReparsePoint(Path: String): Boolean;
var
  Attributes: Cardinal;
begin
  Attributes := GetFileAttributesW(Path);
  Result := (Attributes <> $FFFFFFFF) and ((Attributes and $0400) <> 0);
end;

function HasReparseAncestor(Path: String): Boolean;
var
  Parent: String;
begin
  Result := False;
  while Path <> '' do begin
    if IsReparsePoint(Path) then begin
      Result := True;
      Exit;
    end;
    if SamePath(Path, ExtractFileDrive(Path) + '\') then
      Exit;
    Parent := ExtractFileDir(Path);
    if SamePath(Path, Parent) then
      Exit;
    Path := Parent;
  end;
end;

function DirectoryHasEntries(Path: String): Boolean;
var
  Entry: TFindRec;
begin
  Result := False;
  if FindFirst(AddBackslash(Path) + '*', Entry) then begin
    try
      repeat
        Result := (Entry.Name <> '.') and (Entry.Name <> '..');
      until Result or not FindNext(Entry);
    finally
      FindClose(Entry);
    end;
  end;
end;

function NeedsPawnIO: Boolean;
begin
  Result := not (FileExists(ExpandConstant('{commonpf64}\PawnIO\PawnIOLib.dll')) and
    RegKeyExists(HKLM64, 'SYSTEM\CurrentControlSet\Services\PawnIO'));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  At, ProgramDir, RegistryDir: String;
#ifndef SetupQA
  PawnInstaller: String;
  Code: Integer;
#endif
begin
  Result := '';
  At := RemoveBackslashUnlessRoot(ExpandConstant('{app}'));
  ProgramDir := ExpandConstant('{commonpf64}\{#ProductKey}');
  if not SamePath(At, ProgramDir) then begin
    Result := '请选择安装程序提供的 Program Files 目录。';
    Exit;
  end;
  if HasReparseAncestor(At) or
    IsReparsePoint(AddBackslash(At) + AppExe) or
    IsReparsePoint(AddBackslash(At) + DaemonExe) then begin
    Result := '请选择没有重定向或链接的 Program Files 目录。';
    Exit;
  end;
  if DirectoryHasEntries(At) then begin
    if not RegQueryStringValue(HKLM64, 'SOFTWARE\{#ProductKey}', 'InstallPath', RegistryDir) or
      not SamePath(RemoveBackslashUnlessRoot(RegistryDir), At) then begin
      Result := '安装目录已含有文件，且未识别为已有安装。请先确认该目录的内容。';
      Exit;
    end;
  end;
#ifndef SetupQA
  if WizardIsTaskSelected('pawnio') and NeedsPawnIO then begin
    try
      DownloadTemporaryFile(PawnIOUrl, 'PawnIO_setup.exe', PawnIOHash, nil);
    except
      Result := '无法下载或校验 PawnIO 安装包。可取消该选项并单独安装官方驱动。';
      Exit;
    end;
    PawnInstaller := ExpandConstant('{tmp}\PawnIO_setup.exe');
    if not Exec(PawnInstaller, '-install -silent', '', SW_HIDE, ewWaitUntilTerminated, Code) then begin
      Result := '无法启动 PawnIO 安装程序。';
      Exit;
    end;
    if Code = 3010 then
      PawnIORestartNeeded := True
    else if (Code <> 0) and not ((Code = 183) and not NeedsPawnIO) then
      Result := Format('PawnIO 安装返回错误码 %d。', [Code]);
    if (Result = '') and not PawnIORestartNeeded and NeedsPawnIO then
      Result := 'PawnIO 安装已退出，但尚未检测到驱动文件和服务。';
  end;
#endif
end;

function NeedRestart: Boolean;
begin
  Result := PawnIORestartNeeded;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  SourceDir: String;
begin
  if CurStep <> ssPostInstall then
    Exit;
  SourceDir := ExpandConstant('{app}\third-party\pawnio');
  if HasReparseAncestor(SourceDir) or not FileExists(SourceDir + '\PawnIO.Modules-source.tar.xz') then
    Exit;
  DeleteFile(SourceDir + '\PawnIO.Modules-0.2.9-source.zip');
  DeleteFile(SourceDir + '\PawnIO.Modules-0.2.11-source.zip');
end;

procedure RemoveStartupTasks;
var
  Service, RootFolder, Tasks, Task, Definition, Action: Variant;
  Index: Integer;
  ExePath, TaskName: String;
begin
  ExePath := ExpandConstant('{app}\' + AppExe);
  try
    Service := CreateOleObject('Schedule.Service');
    Service.Connect();
    RootFolder := Service.GetFolder('\');
    Tasks := RootFolder.GetTasks(1);
    for Index := Tasks.Count downto 1 do begin
      Task := Tasks.Item(Index);
      TaskName := Task.Name;
      if Pos('{#ProductKey}.S-1-', TaskName) = 1 then begin
        Definition := Task.Definition;
        if Definition.RegistrationInfo.Source = 'XiaoXinFanControl-82L5-UserLogon' then begin
          if Definition.Actions.Count = 1 then begin
            Action := Definition.Actions.Item(1);
            if SamePath(Action.Path, ExePath) then
              RootFolder.DeleteTask(TaskName, 0);
          end;
        end;
      end;
    end;
  except
    Log('Could not query or remove this installation''s logon task: ' + GetExceptionMessage);
  end;
end;

#ifndef SetupQA
function CloseRunningInstance(Silent: Boolean): Boolean;
var
  Wnd: HWND;
  Attempt: Integer;
begin
  Result := True;
  if not CheckForMutexes(AppMutexNames) then
    Exit;

  if not Silent then begin
    if MsgBox('检测到小新风扇控制正在运行，是否自动交还固件风扇控制并关闭旧版以继续？',
        mbConfirmation, MB_YESNO) <> IDYES then begin
      Result := False;
      Exit;
    end;
  end;

  Wnd := FindWindowByClassName(TrayWindowClass);
  if Wnd <> 0 then
    PostMessage(Wnd, WM_CLOSE, 0, 0);

  for Attempt := 1 to 50 do begin
    Sleep(100);
    if not CheckForMutexes(AppMutexNames) then
      Exit;
  end;

  if not Silent then
    MsgBox('旧版小新风扇控制未能在 5 秒内退出，请手动在系统托盘退出后重试。',
      mbError, MB_OK);
  Result := False;
end;
#endif

function InitializeSetup(): Boolean;
begin
#ifdef SetupQA
  Result := True;
#else
  Result := CloseRunningInstance(WizardSilent);
#endif
end;

function InitializeUninstall(): Boolean;
begin
#ifdef SetupQA
  Result := True;
#else
  Result := CloseRunningInstance(UninstallSilent);
#endif
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    RemoveStartupTasks;
end;
