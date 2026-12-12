; =====================================================================
;  梦之音乐 DreamMusic —— Inno Setup 安装脚本（WinForms + WebView2 版）
;  由 GitHub Actions（windows-latest）调用 ISCC 编译成单个 Setup.exe
;  相对路径均以本文件所在目录 installer\ 为基准
;  构建前需要的两个前置安装包放在 installer\redist\（由 workflow 下载）
; =====================================================================

#define MyAppName "梦之音乐"
#define MyAppNameEn "DreamMusic"
#define MyAppVersion "1.2.0"
#define MyAppPublisher "guanyanxiao"
#define MyAppURL "https://github.com/guanyanxiao/DreamMusic1.0"
#define MyAppExeName "梦之音乐.exe"
#define AppIcon "..\src\DreamMusic.Desktop\app_icon.ico"
#define PublishDir "..\publish\win"
#define RedistDir "redist"

[Setup]
AppId={{5E1B27C4-7A3D-4F8E-9C60-1D2E3F4A5B6C}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}/issues
AppUpdatesURL={#MyAppURL}/releases
VersionInfoVersion=1.2.0.0
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} 安装程序
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion=1.2.0.0

; 默认装到 Program Files\DreamMusic，向导里用户可自由改路径
DefaultDirName={autopf}\{#MyAppNameEn}
DefaultGroupName={#MyAppName}
DisableDirPage=no
DisableProgramGroupPage=yes
AllowNoIcons=yes

; 输出
OutputDir=output
OutputBaseFilename={#MyAppNameEn}-Setup-{#MyAppVersion}
SetupIconFile={#AppIcon}
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName} {#MyAppVersion}

; 压缩
Compression=lzma2/max
SolidCompression=yes

; 外观
WizardStyle=modern
WizardSizePercent=105

; 64 位 NT6.1(7)+，实际最低 Win10 1809（WebView2 要求）
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
MinVersion=10.0.17763
PrivilegesRequired=admin
PrivilegesRequiredOverridesAllowed=dialog

; 安装/卸载前自动结束正在运行的旧版本（含 WebView2 子进程）
CloseApplications=yes
CloseApplicationsFilter=*.exe
RestartApplications=no
AppMutex=Local\DreamMusic.Shell.SingleInstance

[Languages]
; 默认即简体中文；中文语言文件由 workflow 下载到 Inno 的 Languages 目录
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "快捷方式："; Flags: checkedonce
Name: "startmenuicon"; Description: "创建开始菜单快捷方式"; GroupDescription: "快捷方式："; Flags: checkedonce

[InstallDelete]
; 升级时先清掉前端与运行库目录，避免旧文件残留导致界面错乱
Type: filesandordirs; Name: "{app}\wwwroot"
Type: filesandordirs; Name: "{app}\runtimes"

[Files]
; 主程序（framework-dependent 发布目录，全部打包）
Source: "{#PublishDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
; 运行环境安装包：仅在检测到缺失时才解压到临时目录，装完即删
Source: "{#RedistDir}\windowsdesktop-runtime-win-x64.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Check: InstallDotNetRuntime
Source: "{#RedistDir}\MicrosoftEdgeWebview2Setup.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Check: InstallWebView2

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: startmenuicon
Name: "{group}\卸载 {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
; 缺 .NET 8 桌面运行时 → 静默安装（离线，内置安装包）
Filename: "{tmp}\windowsdesktop-runtime-win-x64.exe"; Parameters: "/install /quiet /norestart"; StatusMsg: "正在安装 .NET 8 桌面运行时（约 1-2 分钟）..."; Flags: waituntilterminated runhidden; Check: InstallDotNetRuntime
; 缺 WebView2 → 静默安装（引导器需联网拉取运行时）
Filename: "{tmp}\MicrosoftEdgeWebview2Setup.exe"; Parameters: "/silent /install"; StatusMsg: "正在安装 WebView2 运行时（需联网，约 1-3 分钟）..."; Flags: waituntilterminated runhidden; Check: InstallWebView2
; 安装完成后可选启动
Filename: "{app}\{#MyAppExeName}"; Description: "立即启动{#MyAppName}"; Flags: nowait postinstall skipifsilent

[UninstallDelete]
; 安装目录整体清掉（含日志、临时产物）
Type: filesandordirs; Name: "{app}"

[Code]
var
  DeleteUserData: Boolean;
  NeedDotNet: Boolean;
  NeedWebView2: Boolean;

{ ---------- 运行环境检测 ---------- }

function IsDotNet8DesktopInstalled: Boolean;
var
  Names: TArrayOfString;
  I: Integer;
begin
  Result := False;
  if RegGetValueNames(HKLM64,
       'SOFTWARE\dotnet\Setup\InstalledVersions\x64\sharedfx\Microsoft.WindowsDesktop.App', Names) then
    for I := 0 to GetArrayLength(Names) - 1 do
      if Pos('8.', Names[I]) = 1 then
      begin
        Result := True;
        Exit;
      end;
end;

function HasWebView2In(const BaseDir: String): Boolean;
var
  FindRec: TFindRec;
begin
  Result := False;
  if not DirExists(BaseDir) then Exit;
  if FindFirst(AddBackslash(BaseDir) + '*', FindRec) then
  try
    repeat
      if (FindRec.Attributes and $10 <> 0) and (FindRec.Name <> '.') and (FindRec.Name <> '..') then
        if FileExists(AddBackslash(BaseDir) + FindRec.Name + '\msedgewebview2.exe') then
        begin
          Result := True;
          Exit;
        end;
    until not FindNext(FindRec);
  finally
    FindClose(FindRec);
  end;
end;

function IsWebView2Installed: Boolean;
begin
  Result := HasWebView2In(ExpandConstant('{commonpf}\Microsoft\EdgeWebView\Application'))
         or HasWebView2In(ExpandConstant('{commonpf32}\Microsoft\EdgeWebView\Application'))
         or HasWebView2In(ExpandConstant('{localappdata}\Microsoft\EdgeWebView\Application'));
end;

function InstallDotNetRuntime: Boolean;
begin
  Result := NeedDotNet;
end;

function InstallWebView2: Boolean;
begin
  Result := NeedWebView2;
end;

{ ---------- 安装前：缺环境就提醒 ---------- }

function InitializeSetup: Boolean;
var
  Missing: String;
begin
  Result := True;
  NeedDotNet := not IsDotNet8DesktopInstalled;
  NeedWebView2 := not IsWebView2Installed;

  Missing := '';
  if NeedDotNet then
    Missing := Missing + '   ·  .NET 8 桌面运行时（Desktop Runtime x64）' + #13#10;
  if NeedWebView2 then
    Missing := Missing + '   ·  Microsoft Edge WebView2 运行时' + #13#10;

  if Missing <> '' then
  begin
    if MsgBox('检测到本机缺少「{#MyAppName}」运行所需的组件：' + #13#10 + #13#10 +
        Missing + #13#10 +
        '安装程序已内置这两个组件的安装包，会在复制文件之前自动装好：' + #13#10 +
        '   · .NET 8 桌面运行时：离线安装，无需联网' + #13#10 +
        '   · WebView2 运行时：需要联网（引导器约 2 MB，运行库约 120 MB）' + #13#10 + #13#10 +
        '是否继续安装？', mbConfirmation, MB_YESNO) = IDNO then
      Result := False;
  end;
end;

{ ---------- 卸载：用户数据清理询问 ---------- }

function UserDataExists: Boolean;
begin
  Result := DirExists(ExpandConstant('{userappdata}\DreamMusic')) or
            DirExists(ExpandConstant('{userlocalappdata}\DreamMusicShell'));
end;

function InitializeUninstall: Boolean;
var
  Form: TSetupForm;
  Lbl: TNewStaticText;
  Chk: TNewCheckBox;
  OkBtn, CancelBtn: TNewButton;
begin
  Result := True;
  DeleteUserData := True;   { 默认清理；静默卸载同样按默认处理 }

  if UninstallSilent or (not UserDataExists) then Exit;

  Form := TSetupForm.CreateNew(Application);
  Form.Caption := '卸载 {#MyAppName}';
  Form.BorderStyle := bsDialog;
  Form.ClientWidth := ScaleX(470);
  Form.ClientHeight := ScaleY(232);
  Form.Position := poScreenCenter;

  Lbl := TNewStaticText.Create(Form);
  Lbl.Parent := Form;
  Lbl.Left := ScaleX(18);
  Lbl.Top := ScaleY(16);
  Lbl.Width := Form.ClientWidth - ScaleX(36);
  Lbl.Height := ScaleY(112);
  Lbl.AutoSize := False;
  Lbl.WordWrap := True;
  Lbl.Caption :=
    '即将卸载「{#MyAppName}」：安装目录、桌面/开始菜单快捷方式、' +
    '以及写入系统的音频关联信息都会被清除。' + #13#10 + #13#10 +
    '是否同时清理本应用的用户数据（默认勾选）？' + #13#10 +
    '包含：播放设置、播放统计、上次播放的会话/播放列表、歌词缓存、' +
    '封面与标签缓存、WebView2 页面缓存。' + #13#10 +
    '注意：不会删除你的音乐文件，也不会修改音乐文件里的标签。';

  Chk := TNewCheckBox.Create(Form);
  Chk.Parent := Form;
  Chk.Left := ScaleX(18);
  Chk.Top := ScaleY(132);
  Chk.Width := Form.ClientWidth - ScaleX(36);
  Chk.Caption := '清理用户数据（推荐；取消勾选则保留，重装后设置和统计还在）';
  Chk.Checked := True;

  OkBtn := TNewButton.Create(Form);
  OkBtn.Parent := Form;
  OkBtn.Caption := '确定';
  OkBtn.ModalResult := mrOk;
  OkBtn.Width := ScaleX(96);
  OkBtn.Height := ScaleY(30);
  OkBtn.Left := Form.ClientWidth - ScaleX(96) * 2 - ScaleX(34);
  OkBtn.Top := Form.ClientHeight - ScaleY(30) - ScaleY(18);
  OkBtn.Default := True;

  CancelBtn := TNewButton.Create(Form);
  CancelBtn.Parent := Form;
  CancelBtn.Caption := '取消';
  CancelBtn.ModalResult := mrCancel;
  CancelBtn.Width := ScaleX(96);
  CancelBtn.Height := ScaleY(30);
  CancelBtn.Left := Form.ClientWidth - ScaleX(96) - ScaleX(18);
  CancelBtn.Top := Form.ClientHeight - ScaleY(30) - ScaleY(18);
  CancelBtn.Cancel := True;

  Form.ActiveControl := Chk;

  try
    if Form.ShowModal = mrOk then
      DeleteUserData := Chk.Checked
    else
      Result := False;
  finally
    Form.Free;
  end;
end;

{ ---------- 卸载：清注册表关联 ---------- }

procedure CleanAssociations;
var
  Ex: array[0..11] of String;
  I: Integer;
begin
  Ex[0] := '.mp3';  Ex[1] := '.flac'; Ex[2] := '.wav';  Ex[3] := '.m4a';
  Ex[4] := '.aac';  Ex[5] := '.ogg';  Ex[6] := '.opus'; Ex[7] := '.wma';
  Ex[8] := '.ape';  Ex[9] := '.wv';   Ex[10] := '.aiff'; Ex[11] := '.aif';

  RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\DreamMusic.AudioFile');
  RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\Applications\{#MyAppExeName}');
  RegDeleteKeyIncludingSubkeys(HKCU, 'Software\{#MyAppName}');
  RegDeleteValue(HKCU, 'Software\RegisteredApplications', '{#MyAppName}');

  for I := 0 to 11 do
  begin
    RegDeleteKeyIncludingSubkeys(HKCU, 'Software\Classes\' + Ex[I] + '\OpenWithList\{#MyAppExeName}');
    RegDeleteValue(HKCU, 'Software\Classes\' + Ex[I] + '\OpenWithProgids', 'DreamMusic.AudioFile');
  end;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  TempDir: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    CleanAssociations;
    TempDir := GetEnv('TEMP');
    DeleteFile(TempDir + '\dm-shell.log');
    DeleteFile(TempDir + '\dm-backdrop.log');
  end;

  if (CurUninstallStep = usPostUninstall) and DeleteUserData then
  begin
    DelTree(ExpandConstant('{userappdata}\DreamMusic'), True, True, True);
    DelTree(ExpandConstant('{userlocalappdata}\DreamMusicShell'), True, True, True);
  end;
end;