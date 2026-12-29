function Test-HayattyInstallerHost([uint32] $InstallerId, [uint32[]] $Running, [object[]] $Processes) {
    $byId = @{}
    foreach ($process in $Processes) {
        $byId[[uint32]$process.ProcessId] = $process
    }

    $child = $byId[$InstallerId]
    while ($child -and $child.ProcessId) {
        if ($child.ProcessId -in $Running) { return $true }
        # Removing visited rows also bounds the walk if the snapshot contains a cycle.
        $byId.Remove([uint32]$child.ProcessId)
        $parent = $byId[[uint32]$child.ParentProcessId]
        if (-not $parent) { break }
        # Windows retains the original parent PID after exit. Only a strictly
        # newer process proves reuse, even when the timestamps have low precision.
        if ($parent.CreationDate -and $child.CreationDate -and
            $parent.CreationDate -gt $child.CreationDate) { break }
        $child = $parent
    }
    return $false
}
