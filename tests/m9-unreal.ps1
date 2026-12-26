#requires -Version 7.3
# Opt-in Win64 C++ acceptance against an installed engine. No Horde or UAT.
param([Parameter(Mandatory)][string]$EngineRoot, [string]$BinDir, [switch]$CheckAuth)
$ErrorActionPreference = 'Stop'
$engine = (Resolve-Path -LiteralPath (Join-Path $EngineRoot 'Engine')).Path
$version = Get-Content -Raw -LiteralPath "$engine/Build/Build.version" | ConvertFrom-Json
$build = "$($version.MajorVersion).$($version.MinorVersion).$($version.PatchVersion)-$($version.Changelist)"
if ($build -notin '5.8.4-58902052','5.9.0-61469031' -or !(Test-Path "$engine/Build/InstalledBuild.txt")) {
    throw "Unsupported engine build $build"
}
$dotnet = "$engine/Binaries/ThirdParty/DotNet/10.0/win-x64/dotnet.exe"
$ubt = "$engine/Binaries/DotNET/UnrealBuildTool/UnrealBuildTool.dll"
$base = (Resolve-Path -LiteralPath (Split-Path -Parent $PSScriptRoot)).Path
$work = Join-Path $base ("target/m9-" + [guid]::NewGuid().ToString('N').Substring(0,10))

function New-ProbeProject([string]$project) {
    New-Item -ItemType Directory -Path "$project/Source/Probe","$project/Content","$project/Config" -Force | Out-Null
    '{"FileVersion":3,"DisableEnginePluginsByDefault":true,"Modules":[{"Name":"Probe","Type":"Runtime"}]}' |
        Set-Content -LiteralPath "$project/Probe.uproject"
    @'
using UnrealBuildTool;
public class ProbeTarget : TargetRules
{
    public ProbeTarget(TargetInfo target) : base(target)
    {
        Type = TargetType.Game;
        DefaultBuildSettings = BuildSettingsVersion.Latest;
        IncludeOrderVersion = EngineIncludeOrderVersion.Latest;
        ExtraModuleNames.Add("Probe");
    }
}
'@ | Set-Content -LiteralPath "$project/Source/Probe.Target.cs"
    @'
using UnrealBuildTool;
public class Probe : ModuleRules
{
    public Probe(ReadOnlyTargetRules target) : base(target)
    {
        bUseUnity = false;
        PCHUsage = PCHUsageMode.NoPCHs;
        PrivateDependencyModuleNames.AddRange(new[] { "Core", "CoreUObject", "Engine" });
    }
}
'@ | Set-Content -LiteralPath "$project/Source/Probe/Probe.Build.cs"
    @'
#include "Modules/ModuleManager.h"
#include <cstdlib>
IMPLEMENT_PRIMARY_GAME_MODULE(FDefaultGameModuleImpl, Probe, "Probe");
int PartA();
int PartB();
int PartC();
// Exercise the linked game binary before UE attempts to load cooked content.
struct SmelterProbeCheck {
    SmelterProbeCheck() { std::_Exit(PartA() + PartB() + PartC()); }
};
static SmelterProbeCheck SmelterCheck;
'@ | Set-Content -LiteralPath "$project/Source/Probe/Probe.cpp"
    'int PartA() { return 11; }' | Set-Content -LiteralPath "$project/Source/Probe/PartA.cpp"
    'int PartB() { return 14; }' | Set-Content -LiteralPath "$project/Source/Probe/PartB.cpp"
    'int PartC() { return 17; }' | Set-Content -LiteralPath "$project/Source/Probe/PartC.cpp"
}

function Invoke-ProbeProcess([string]$file, [string[]]$params, [string]$dir, [int]$expected = 0) {
    $start = [Diagnostics.ProcessStartInfo]::new($file)
    $start.WorkingDirectory = $dir
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    foreach ($arg in $params) { $start.ArgumentList.Add($arg) }
    foreach ($key in @($start.Environment.Keys)) {
        if ($key -match '^(UBT_|UBA_|UE_HORDE|HORDE_|UE_XMLCONFIG|UE_BUILD_)') { [void]$start.Environment.Remove($key) }
    }
    $start.Environment['IsBuildMachine'] = '1'
    $start.Environment['TEMP'] = $dir
    $start.Environment['TMP'] = $dir
    $start.Environment['DOTNET_CLI_HOME'] = $dir
    $start.Environment['DOTNET_CLI_TELEMETRY_OPTOUT'] = '1'
    $proc = [Diagnostics.Process]::Start($start)
    try {
        $stdout = $proc.StandardOutput.ReadToEndAsync()
        $stderr = $proc.StandardError.ReadToEndAsync()
        if (!$proc.WaitForExit(300000)) { $proc.Kill($true); throw 'UE probe timed out' }
        $log = $stdout.Result + $stderr.Result
        if ($proc.ExitCode -ne $expected) {
            Write-Host ($log -split '\r?\n' | Select-Object -First 30 | Out-String)
            throw "Probe exit code $($proc.ExitCode), expected $expected"
        }
        $log
    } finally { $proc.Dispose() }
}

if ($BinDir) {
    try {
        New-ProbeProject $work
        @{engine_root = (Split-Path $engine -Parent); engine_build = $build} | ConvertTo-Json | Set-Content -LiteralPath "$work/engine.json"
        & node "$PSScriptRoot/m9-unreal.mjs" --bin-dir $BinDir --vcs $work
        if ($LASTEXITCODE) { throw "Smelter UBA acceptance failed ($LASTEXITCODE)" }
    } finally {
        if ((Resolve-Path -LiteralPath $work).Path -eq [IO.Path]::GetFullPath($work) -and (Split-Path $work -Leaf) -match '^m9-[0-9a-f]{10}$') {
            Remove-Item -Recurse -Force -LiteralPath $work
        }
    }
    return
}

# UBT always writes Trace.uba to this fixed location in build-machine mode.
# Reserve it exclusively. Never rotate or remove someone else's traces.
$logs = Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'AutomationTool/Saved/Logs'
$trace = Join-Path $logs 'Trace.uba'
if (Test-Path -LiteralPath $logs) { throw 'Existing build-machine logs. Use a dedicated test account.' }
$created = @()
for ($p=$logs; !(Test-Path -LiteralPath $p); $p=Split-Path -Parent $p) { $created += $p }
New-Item -ItemType Directory -Path $logs | Out-Null
try {
    New-Item -ItemType Directory -Path $work | Out-Null
    if ($CheckAuth) {
        New-ProbeProject $work
        & node "$PSScriptRoot/m9-unreal.mjs" --auth $engine $work
        if ($LASTEXITCODE) { throw "Local UBT auth check failed ($LASTEXITCODE)" }
        return
    }
    foreach ($mode in 'plain','local') {
        $dir = Join-Path $work $mode
        New-ProbeProject $dir
        # XmlConfigData serialization v2, no config inputs or overrides.
        [IO.File]::WriteAllBytes("$dir/config.bin", [byte[]](2,0,0,0,0,0,0,0,0,0,0,0))
        $options = @($ubt, 'Probe', 'Win64', 'Development', "-Project=$dir/Probe.uproject",
            "-XmlConfigCache=$dir/config.bin","-Log=$dir/build.log", "-UBARootDir=$dir/uba",
            '-NoXGE','-NoSNDBS','-NoFASTBuild','-UBADisableHorde','-UBADisableRemote','-nocache')
        $options += if ($mode -eq 'plain') { '-NoUBA' } else { '-UBA' }
        foreach ($pass in 'clean','repeat') {
            $timer = [Diagnostics.Stopwatch]::StartNew()
            $log = Invoke-ProbeProcess $dotnet $options $dir
            $timer.Stop()
            if (Test-Path -LiteralPath $trace) { Move-Item -LiteralPath $trace -Destination "$dir/$pass.uba" }
            $lines = $log -split '\r?\n'
            $lines | Where-Object { $_ -match '^(Using Visual Studio|Using Unreal Build|\[\d+/\d+\].*(Compile \[|Link \[)|Target is up to date|Result:)' }
            if ($log -match 'RemoteExecutor|Connected to .*under lease' -or $log -notmatch 'Result: Succeeded') {
                throw 'Expected a successful local build'
            }
            if ($pass -eq 'clean') {
                foreach ($file in 'PartA','PartB','PartC','Probe') {
                    $action = @($lines -match "^\[\d+/\d+\].*Compile \[x64\] $file\.cpp")
                    if ($action.Count -ne 1 -or ($action[0].Contains('[NoUba]') -ne ($mode -eq 'plain'))) {
                        throw "Expected one $mode compile of $file"
                    }
                }
                if ($log -notmatch 'Link \[x64\] Probe.exe' -or $log -notmatch 'Using Unreal Build Accelerator local executor') {
                    throw 'Missing link or executor evidence'
                }
            } elseif ($log -notmatch 'Target is up to date' -or $log -match 'Compile \[x64\]') {
                throw 'Unexpected incremental work'
            }
            Invoke-ProbeProcess "$dir/Binaries/Win64/Probe.exe" @('-unattended','-nullrhi','-nosound') $dir 42 | Out-Null
            $bytes = (Get-ChildItem -LiteralPath $dir -File -Recurse | Measure-Object Length -Sum).Sum
            "UE=$build mode=$mode pass=$pass ms=$($timer.ElapsedMilliseconds) bytes=$bytes check=42"
        }
    }
} finally {
    if (Test-Path -LiteralPath $trace) { Remove-Item -LiteralPath $trace }
    if ($CheckAuth -and (Test-Path -LiteralPath "$logs/config.bin")) { Remove-Item -LiteralPath "$logs/config.bin" }
    foreach ($path in $created) {
        if ((Test-Path -LiteralPath $path) -and !(Get-ChildItem -LiteralPath $path -Force)) { [IO.Directory]::Delete($path) }
    }
    if ((Test-Path -LiteralPath $work) -and (Resolve-Path -LiteralPath $work).Path -eq [IO.Path]::GetFullPath($work) -and (Split-Path $work -Leaf) -match '^m9-[0-9a-f]{10}$') {
        Remove-Item -Recurse -Force -LiteralPath $work
    }
}
