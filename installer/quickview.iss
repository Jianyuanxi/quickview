; QuickView 安装包（Inno Setup 6）。用 installer\build.ps1 构建：它先 cargo build --release 再传入版本号。
;
; 按当前用户安装到 %LOCALAPPDATA%\Programs\QuickView，不需要管理员权限。
; 开机自启由 QuickView 自己在第一次运行时建（启动文件夹 QuickView.lnk），安装包不写启动项。
; 程序内更新（src\update.rs）用 /VERYSILENT /UPDATED=1 运行本安装包：装完自动打开新版本，装失败就打开原来的版本。
; 卸载：结束 QuickView，删自启快捷方式和它在“设置 > 启动应用”里的开关记录，删数据目录 %LOCALAPPDATA%\QuickView（缓存和 WebView2 数据）。

#ifndef AppVersion
  #define AppVersion "0.0.0"
#endif
#ifndef Exe
  #define Exe "..\target\release"
#endif

[Setup]
AppId={{6B0F3B8E-4C2A-4F1D-9E57-2C8D1A7B5E31}
AppName=QuickView
AppVersion={#AppVersion}
AppVerName=QuickView {#AppVersion}
AppPublisher=Jianyuanxi
AppPublisherURL=https://github.com/Jianyuanxi/quickview
VersionInfoVersion={#AppVersion}
DefaultDirName={localappdata}\Programs\QuickView
DefaultGroupName=QuickView
DisableDirPage=yes
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
OutputDir=..\dist
OutputBaseFilename=QuickView-{#AppVersion}-Setup
SetupIconFile=..\assets\app.ico
UninstallDisplayIcon={app}\QuickView.exe
UninstallDisplayName=QuickView
WizardStyle=modern
Compression=lzma2/ultra64
SolidCompression=yes
; 正在运行的 QuickView 在 PrepareToInstall 里结束
CloseApplications=no
RestartApplications=no

[Languages]
Name: "zh"; MessagesFile: "ChineseSimplified.isl"

[Messages]
RetryCancelSelectAction=请选择操作
RetryCancelRetry=重试(&T)
RetryCancelCancel=取消(&C)

[Tasks]
Name: "desktopicon"; Description: "创建桌面快捷方式"; GroupDescription: "快捷方式："; Flags: unchecked

[Files]
Source: "{#Exe}\quickview.exe"; DestDir: "{app}"; DestName: "QuickView.exe"; Flags: ignoreversion
Source: "..\assets\app.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\assets\ocr\*.onnx"; DestDir: "{app}\ocr"; Flags: ignoreversion
Source: "..\assets\pdfjs\*"; DestDir: "{app}\pdfjs"; Flags: ignoreversion recursesubdirs

[Icons]
Name: "{userprograms}\QuickView"; Filename: "{app}\QuickView.exe"; Comment: "选中文件按空格预览"
Name: "{userdesktop}\QuickView"; Filename: "{app}\QuickView.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\QuickView.exe"; Description: "启动 QuickView"; Flags: postinstall nowait skipifsilent
Filename: "{app}\QuickView.exe"; Parameters: "--updated"; Flags: nowait; Check: IsUpdate

[UninstallDelete]
Type: files; Name: "{userstartup}\QuickView.lnk"
Type: filesandordirs; Name: "{localappdata}\QuickView"
Type: dirifempty; Name: "{app}"

[Registry]
; 系统通知里显示的名称和图标（update.rs 的 AUMID）
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\Jianyuanxi.QuickView"; ValueType: string; ValueName: "DisplayName"; ValueData: "QuickView"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\AppUserModelId\Jianyuanxi.QuickView"; ValueType: string; ValueName: "IconUri"; ValueData: "{app}\app.ico"
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder"; ValueName: "QuickView.lnk"; Flags: uninsdeletevalue dontcreatekey; ValueType: none

[Code]
var
  Installed: Boolean;

function IsUpdate(): Boolean;
begin
  Result := ExpandConstant('{param:UPDATED|0}') = '1';
end;

procedure KillQuickView(Tree: String);
var
  Code: Integer;
begin
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/f ' + Tree + '/im QuickView.exe', '', SW_HIDE, ewWaitUntilTerminated, Code);
  { WebView2 子进程跟着退出要一点时间，等它们放开数据目录 }
  Sleep(800);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  { 程序内更新时本安装包是 QuickView 的子进程，带 /t（连子进程一起结束）会把自己也结束掉；那时 QuickView 已自己退出，这里只兜底 }
  if IsUpdate() then
    KillQuickView('')
  else
    KillQuickView('/t ');
  Result := '';
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  if CurStep = ssPostInstall then
    Installed := True;
end;

procedure DeinitializeSetup();
var
  Code: Integer;
begin
  { 程序内更新没装成：把原来的版本重新打开，别让预览功能就此消失 }
  if IsUpdate() and not Installed then
    Exec(ExpandConstant('{localappdata}\Programs\QuickView\QuickView.exe'), '', '', SW_SHOWNORMAL, ewNoWait, Code);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    KillQuickView('/t ');
  { [UninstallDelete] 删数据目录时 WebView2 可能还没完全退出，最后再删一次 }
  if CurUninstallStep = usPostUninstall then
    DelTree(ExpandConstant('{localappdata}\QuickView'), True, True, True);
end;
