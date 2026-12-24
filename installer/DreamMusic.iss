; =====================================================================
;  梦之音乐 DreamMusic —— Inno Setup 安装脚本（Rust + Tauri 2 版）
;  由 GitHub Actions（windows-latest）调用 ISCC 编译成单个 Setup.exe
;  相对路径均以本文件所在目录 installer\ 为基准
;  前置安装包放在 installer\redist\（由 workflow 下载），只剩 WebView2 引导器
; =====================================================================

#define MyAppName "梦之音乐"
#define MyAppNameEn "DreamMusic"
; 版本号由调用方从仓库根 VERSION 文件传入（ISCC /DMyAppVersion=... /DMyAppVersionWin=...），
; 本文件不再写死，避免和 Cargo.toml、tauri.conf.json、安装包、关于页对不上。
; 下面的值只是没传时的兜底。
#ifndef MyAppVersion
  #define MyAppVersion "0.0.0"
#endif
#ifndef MyAppVersionWin
  #define MyAppVersionWin "0.0.0.0"
#endif
#define MyAppPublisher "guanyanxiao"
#define MyAppURL "https://github.com/guanyanxiao/DreamMusic"
#define MyAppExeName "梦之音乐.exe"
#define AppIcon "..\src-tauri\icons\icon.ico"
; cargo build --release 的产物由 workflow 复制到这里并改名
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
VersionInfoVersion={#MyAppVersionWin}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription={#MyAppName} 安装程序
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersionWin}
VersionInfoCopyright=Copyright (C) 2026 guanyanxiao

; 默认装到 Program Files\DreamMusic，向导里用户可自由改路径
DefaultDirName={autopf}\{#MyAppNameEn}
DefaultGroupName={#MyAppName}
DisableDirPage=auto
DisableProgramGroupPage=yes
AllowNoIcons=yes
; 重装、覆盖安装时不再问“文件夹已存在，是否仍安装到该文件夹”：
; 路径是用户自己选过的，直接铺文件当修复用。
DirExistsWarning=no

; 安装前必须同意的许可协议与免责声明（UTF-8 带 BOM 的纯文本，
; 相对本文件所在目录）。用户必须选“我接受本协议”，否则装不下去。
LicenseFile=协议与声明.txt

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

; 安装/卸载前自动结束正在运行的旧版本（含 WebView2 子进程）。
; force：叫不动就直接结束，不再弹“请先关闭程序”，也不把替换动作推到重启。
CloseApplications=force
CloseApplicationsFilter=*.exe
RestartApplications=no

[Languages]
; 默认即简体中文；中文语言文件由 workflow 下载到 Inno 的 Languages 目录
Name: "chinesesimplified"; MessagesFile: "compiler:Languages\ChineseSimplified.isl"

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "快捷方式："
Name: "startmenuicon"; Description: "创建开始菜单快捷方式"; GroupDescription: "快捷方式："

[InstallDelete]
; 覆盖安装时清掉旧 C# 版本留下的东西：那套是 .NET 发布目录，
; 留着 wwwroot / runtimes / 一堆 dll 不但没用，还会被误当成新版本的资源。
Type: filesandordirs; Name: "{app}\wwwroot"
Type: filesandordirs; Name: "{app}\runtimes"
Type: files; Name: "{app}\*.dll"
Type: files; Name: "{app}\*.json"
Type: files; Name: "{app}\*.pdb"
Type: files; Name: "{app}\DreamMusic*.exe"
Type: files; Name: "{app}\createdump.exe"

[Files]
; 主程序与运行时 DLL：界面资源已嵌进 exe，但音频解码和 WebView2 加载器仍需随包携带
Source: "{#PublishDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PublishDir}\audiodec_ffi.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PublishDir}\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#PublishDir}\THIRD-PARTY-NOTICES.txt"; DestDir: "{app}"; Flags: ignoreversion
; WebView2 引导器：仅在检测到运行时缺失时才解压到临时目录，装完即删
Source: "{#RedistDir}\MicrosoftEdgeWebview2Setup.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall; Check: InstallWebView2

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: startmenuicon
Name: "{group}\卸载 {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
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
  NeedWebView2: Boolean;

{ ---------- 结束正在运行的旧程序 ---------- }
{ 本程序点×是收进托盘、进程不退出，Windows 那句“请关闭”对它无效。
   这里直接结束进程树（含 WebView2 子进程）：文件锁放开之后，
   安装器才能原地覆盖文件，而不是把替换动作推给“下次重启”。 }
procedure KillApp;
var
  R: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM "{#MyAppExeName}"', '',
       SW_HIDE, ewWaitUntilTerminated, R);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM "DreamMusic.exe"', '',
       SW_HIDE, ewWaitUntilTerminated, R);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/F /T /IM "dreammusic.exe"', '',
       SW_HIDE, ewWaitUntilTerminated, R);
  Sleep(800);
end;

{ 复制文件之前先清场：这一步决定“覆盖安装”能不能当修复用 }
function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  KillApp;
  Result := '';
end;

{ ---------- 运行环境检测 ---------- }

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

function InstallWebView2: Boolean;
begin
  Result := NeedWebView2;
end;

{ ---------- 许可协议页：必须用户自己勾选同意 ---------- }
{ Inno 默认会把“我同意”预先选上，等于没问。
   这里进页面时两项都不选、下一步置灰，用户点了「我同意此协议」才放行。 }
procedure CurPageChanged(CurPageID: Integer);
begin
  if CurPageID = wpLicense then
  begin
    WizardForm.LicenseAcceptedRadio.Checked := False;
    WizardForm.LicenseNotAcceptedRadio.Checked := False;
    WizardForm.NextButton.Enabled := False;
  end;
end;

{ ---------- 安装前：缺环境就提醒 ---------- }
function InitializeSetup: Boolean;
begin
  Result := True;
  NeedWebView2 := not IsWebView2Installed;

  if NeedWebView2 then
  begin
    if MsgBox('检测到本机缺少「{#MyAppName}」运行所需的组件：' + #13#10 + #13#10 +
        '   ·  Microsoft Edge WebView2 运行时' + #13#10 + #13#10 +
        '安装程序已内置微软官方引导器，会在复制文件之后自动装好（需要联网，约 1-3 分钟）。' + #13#10 +
        '也可以取消安装，自己去微软官网装好运行时再来。' + #13#10 + #13#10 +
        '是否继续安装？', mbConfirmation, MB_YESNO) = IDNO then
      Result := False;
  end;
end;

{ ---------- 卸载：用户数据清理询问 ---------- }

function UserDataExists: Boolean;
begin
  Result := DirExists(ExpandConstant('{userappdata}\DreamMusic')) or
            DirExists(ExpandConstant('{localappdata}\DreamMusicShell'));
end;

function InitializeUninstall: Boolean;
begin
  Result := True;
  { 卸载器同样是“一进来就清场”，否则卸载程序自己也会先弹“请先关闭程序” }
  KillApp;
  DeleteUserData := True;   { 默认清理；静默卸载同样按默认处理 }

  if UninstallSilent or (not UserDataExists) then Exit;

  { MB_DEFBUTTON1 => 默认按钮是“是”，即默认清理 }
  DeleteUserData := MsgBox(
    '即将卸载「{#MyAppName}」：安装目录、桌面/开始菜单快捷方式，以及写入系统的音频关联信息都会被清除。' + #13#10 + #13#10 +
    '是否同时清理本应用的用户数据（默认：是）？' + #13#10 +
    '包含：曲库索引与播放设置、播放统计、上次播放的会话与播放列表、歌词缓存（含逐字歌词）、封面与标签缓存、WebView2 页面缓存、开机自启动设置。' + #13#10 + #13#10 +
    '注意：不会删除你的音乐文件，也不会修改音乐文件里的标签。' + #13#10 + #13#10 +
    '选择“是”= 清理并卸载；选择“否”= 保留数据只卸载。',
    mbConfirmation, MB_YESNO or MB_DEFBUTTON1) = IDYES;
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
  { 开机自启动项（设置里打开过就会写这一条） }
  RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'DreamMusic');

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
    { 卸载器起手先清场：进程不退，文件就删不掉，卸完会留一个活的尾巴 }
    KillApp;
    CleanAssociations;
    { 旧 C# 版本写在 %TEMP% 里的日志，顺手清掉 }
    TempDir := ExpandConstant('{%TEMP}');
    DeleteFile(TempDir + '\dm-shell.log');
    DeleteFile(TempDir + '\dm-backdrop.log');
    DeleteFile(TempDir + '\dm-lyric.log');
    DeleteFile(TempDir + '\dm-lyric-win.log');
    DeleteFile(TempDir + '\dm-lyric-bmp.png');
  end;

  if (CurUninstallStep = usPostUninstall) and DeleteUserData then
  begin
    DelTree(ExpandConstant('{userappdata}\DreamMusic'), True, True, True);
    DelTree(ExpandConstant('{localappdata}\DreamMusicShell'), True, True, True);
  end;
end;
