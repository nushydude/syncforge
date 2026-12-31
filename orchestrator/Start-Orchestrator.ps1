# Wait for CLI auth, then run all stories until done or STOP
param(
    [int]$PollSeconds = 10,
    [int]$MaxWaitMinutes = 30
)

$ErrorActionPreference = "Stop"
. "$PSScriptRoot\lib\Ensure-AgentPath.ps1"
Ensure-AgentPath
$deadline = (Get-Date).AddMinutes($MaxWaitMinutes)

Write-Host "Waiting for 'agent login' to complete..."
while ((Get-Date) -lt $deadline) {
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $global:LASTEXITCODE = 0
    try {
        $status = & agent status 2>&1 | Out-String
        $exitCode = $LASTEXITCODE
    }
    catch {
        $status = $_.Exception.Message
        $exitCode = 1
    }
    finally {
        $ErrorActionPreference = $prevPref
    }
    if ($exitCode -eq 0 -and $status -notmatch "Not logged in") {
        Write-Host "Authenticated. Starting orchestrator."
        & "$PSScriptRoot\Run-All.ps1"
        exit $LASTEXITCODE
    }
    Start-Sleep -Seconds $PollSeconds
}

Write-Error "Timed out waiting for agent login. Run: agent login"
exit 1
