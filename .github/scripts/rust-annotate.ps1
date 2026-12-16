# Runs a cargo command and turns compiler and clippy diagnostics into check annotations,
# so errors are readable through the public API without the job log.
# Usage: rust-annotate.ps1 cargo clippy --message-format=short ...
# The runner starts pwsh with ErrorActionPreference set to Stop, which would end the script
# at the first line cargo writes to stderr.
$ErrorActionPreference = 'Continue'
$PSNativeCommandUseErrorActionPreference = $false
$program = $args[0]
$rest = if ($args.Count -gt 1) { $args[1..($args.Count - 1)] } else { @() }
$output = & $program @rest 2>&1
$code = $LASTEXITCODE
foreach ($line in $output) {
    # Lines from stderr arrive as ErrorRecord objects, their message is the raw line.
    $text = if ($line -is [System.Management.Automation.ErrorRecord]) { $line.Exception.Message } else { "$line" }
    Write-Output $text
    if ($text -match '^(?<file>[^:]+):(?<line>\d+):(?<col>\d+): (?<level>error|warning)(\[[^\]]*\])?: (?<msg>.+)$') {
        $kind = if ($Matches.level -eq 'error') { 'error' } else { 'warning' }
        Write-Output "::$kind file=$($Matches.file),line=$($Matches.line),col=$($Matches.col)::$($Matches.msg)"
    }
}
exit $code
