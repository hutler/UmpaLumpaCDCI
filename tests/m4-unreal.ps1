# Optional Windows acceptance with an installed Unreal Engine, outside the user's projects.
param([Parameter(Mandatory)][string]$EngineRoot)
$ErrorActionPreference = 'Stop'
$engine = (Resolve-Path -LiteralPath (Join-Path $EngineRoot 'Engine')).Path
$work = Join-Path (Split-Path $PSScriptRoot) 'target/m4-ue'
$uat = Join-Path $engine 'Build/BatchFiles/RunUAT.bat'
if (!(Test-Path -LiteralPath $uat -PathType Leaf)) { throw "Missing $uat" }
if (Test-Path "$work/Archive") { throw 'Use an empty target/m4-ue before packaging again.' }
New-Item -ItemType Directory -Force "$work/Probe/Content","$work/Probe/Config" | Out-Null
'{"FileVersion":3,"Category":"Tests","Description":"Smelter local smoke test"}' | Set-Content "$work/Probe/Probe.uproject" -Encoding utf8NoBOM
@'
[/Script/EngineSettings.GameMapsSettings]
GameDefaultMap=/Engine/Maps/Entry
EditorStartupMap=/Engine/Maps/Entry

[/Script/WindowsTargetPlatform.WindowsTargetSettings]
DefaultGraphicsRHI=DefaultGraphicsRHI_DX11
!D3D12TargetedShaderFormats=ClearArray
!D3D11TargetedShaderFormats=ClearArray
+D3D11TargetedShaderFormats=PCD3D_SM5
'@ | Set-Content "$work/Probe/Config/DefaultEngine.ini" -Encoding utf8NoBOM
@'
[/Script/UnrealEd.ProjectPackagingSettings]
bUseZenStore=False
bUseIoStore=False
'@ | Set-Content "$work/Probe/Config/DefaultGame.ini" -Encoding utf8NoBOM
& $uat BuildCookRun "-project=$work/Probe/Probe.uproject" -nop4 -installed -unattended -nocompile -nocompileuat -utf8output -platform=Win64 -clientconfig=Development -cook -map=/Engine/Maps/Entry -stage -pak -archive "-archivedirectory=$work/Archive" -nodebuginfo -nocompileeditor
if ($LASTEXITCODE) { throw "Unreal packaging failed ($LASTEXITCODE)" }
Copy-Item -LiteralPath "$engine/Build/Build.version" -Destination "$work/Build.version"
[System.IO.Compression.ZipFile]::CreateFromDirectory("$work/Archive/Windows","$work/Probe.zip")
Get-FileHash "$work/Probe.zip"
