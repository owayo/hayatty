$ErrorActionPreference = 'Stop'
. "$PSScriptRoot\..\installer-host.ps1"

# Use CIM's UInt32 IDs, while the installer supplies its own ID as an Int32.
$start = [datetime]'2026-01-01T10:00:00'
$terminal = [pscustomobject]@{ ProcessId = [uint32]10; ParentProcessId = [uint32]0; CreationDate = $start }
$shell = [pscustomobject]@{ ProcessId = [uint32]20; ParentProcessId = [uint32]10; CreationDate = $start.AddSeconds(1) }
$installer = [pscustomobject]@{ ProcessId = [uint32]30; ParentProcessId = [uint32]20; CreationDate = $start.AddSeconds(3) }
$snapshot = @($shell, $installer, $terminal)
$running = @(40, 10)

if (-not (Test-HayattyInstallerHost 30 $running $snapshot)) { throw 'Missed the hosting terminal.' }
$terminal.CreationDate = $shell.CreationDate
if (-not (Test-HayattyInstallerHost 30 $running $snapshot)) { throw 'Equal timestamps must preserve the host.' }

# A new terminal can predate the installer but still be newer than its own supposed child.
$terminal.CreationDate = $start.AddSeconds(2)
if (Test-HayattyInstallerHost 30 $running $snapshot) { throw 'Mistook a reused terminal PID for the host.' }
$terminal.CreationDate = $start
$shell.CreationDate = $start.AddSeconds(4)
if (Test-HayattyInstallerHost 30 $running $snapshot) { throw 'Followed a reused shell PID.' }

$shell.CreationDate = $null
if (-not (Test-HayattyInstallerHost 30 $running $snapshot)) { throw 'Lost host protection without a timestamp.' }
if (Test-HayattyInstallerHost 30 $running @($installer, $terminal)) { throw 'Followed a missing shell.' }
$shell.ParentProcessId = [uint32]30
if (Test-HayattyInstallerHost 30 $running $snapshot) { throw 'Followed a cycle.' }
