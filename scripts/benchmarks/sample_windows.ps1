#!/usr/bin/env pwsh
# SPDX-License-Identifier: GPL-3.0-only

# Sample the Windows process tree's CPU time, private bytes and working set. GPU
# counters are best effort and may be absent on a host without a GPU. Attribute
# the counter instance to its PID; do not add GPU memory to process memory.

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [int[]] $RootProcessId,
    [ValidateRange(1, 100000)]
    [int] $Samples = 60,
    [ValidateRange(0.25, 60.0)]
    [double] $IntervalSeconds = 1.0,
    [string] $Output
)

$ErrorActionPreference = 'Stop'

function Get-ProcessMembers {
    param([int[]] $Roots)
    $processes = Get-CimInstance Win32_Process |
        Select-Object ProcessId, ParentProcessId, CreationDate
    $started = @{}
    foreach ($member in $processes) {
        $started[[int]$member.ProcessId] = $member.CreationDate
    }
    $children = @{}
    foreach ($process in $processes) {
        $parent = [int]$process.ParentProcessId
        # An exited process's ID may have been assigned to a newer process.
        if ($started.ContainsKey($parent) -and $started[$parent] -gt $process.CreationDate) {
            continue
        }
        if (-not $children.ContainsKey($parent)) {
            $children[$parent] = [System.Collections.Generic.List[int]]::new()
        }
        $children[$parent].Add([int]$process.ProcessId)
    }
    $seen = [System.Collections.Generic.HashSet[int]]::new()
    $pending = [System.Collections.Generic.Queue[int]]::new()
    foreach ($root in $Roots) {
        if (-not $started.ContainsKey($root)) {
            throw "process tree root exited: $root"
        }
        $pending.Enqueue($root)
    }
    while ($pending.Count -gt 0) {
        $processId = $pending.Dequeue()
        if (-not $seen.Add($processId)) {
            continue
        }
        if ($children.ContainsKey($processId)) {
            foreach ($child in $children[$processId]) {
                $pending.Enqueue($child)
            }
        }
    }
    return @($processes | Where-Object { $seen.Contains([int]$_.ProcessId) })
}

function Get-GpuCommittedBytes {
    param([int[]] $ProcessIds)
    try {
        $samples = (Get-Counter '\GPU Process Memory(*)\Total Committed' -ErrorAction Stop).CounterSamples
        $total = [int64]0
        $matched = $false
        foreach ($sample in $samples) {
            if ($sample.InstanceName -match 'pid_(\d+)') {
                $samplePid = [int]$Matches[1]
                if ($ProcessIds -contains $samplePid) {
                    if ($sample.Status -notin 0,1 -or $sample.CookedValue -lt 0) {
                        return $null
                    }
                    $matched = $true
                    $total += [int64]$sample.CookedValue
                }
            }
        }
        if ($matched) { return $total }
        return $null
    } catch {
        return $null
    }
}

$clock = [System.Diagnostics.Stopwatch]::StartNew()
$lastTimes = @{}
$lastElapsed = 0.0
$roots = @{}
$rows = foreach ($index in 0..($Samples - 1)) {
    $members = @(Get-ProcessMembers -Roots $RootProcessId)
    if (-not $members) {
        throw "no visible process tree for roots: $($RootProcessId -join ',')"
    }
    $processIds = @($members | ForEach-Object { [int]$_.ProcessId })
    $privateBytes = [int64]0
    $workingSetBytes = [int64]0
    $times = @{}
    $cpuSeconds = 0.0
    $complete = $index -gt 0 -and $lastTimes.Count -eq $members.Count
    $read = 0
    foreach ($member in $members) {
        $processId = [int]$member.ProcessId
        if ($RootProcessId -contains $processId) {
            if ($index -gt 0 -and $roots[$processId] -ne $member.CreationDate) {
                throw "process tree root replaced: $processId"
            }
            $roots[$processId] = $member.CreationDate
        }
        try {
            $process = Get-Process -Id $processId -ErrorAction Stop
            $identity = "$processId-$($process.StartTime.Ticks)"
            $seconds = $process.TotalProcessorTime.TotalSeconds
            $private = $process.PrivateMemorySize64
            $working = $process.WorkingSet64
            if ($null -eq $seconds -or $null -eq $private -or $null -eq $working) {
                continue
            }
            $privateBytes += $private
            $workingSetBytes += $working
            $times[$identity] = $seconds
            if ($lastTimes.ContainsKey($identity) -and $seconds -ge $lastTimes[$identity]) {
                $cpuSeconds += $seconds - $lastTimes[$identity]
            } else {
                $complete = $false
            }
            $read++
        } catch {
            # A worker can exit while the tree is sampled.
        }
    }
    $elapsed = $clock.Elapsed.TotalSeconds
    $cores = ''
    if ($complete -and $read -eq $members.Count -and $elapsed -gt $lastElapsed) {
        $cores = [math]::Round($cpuSeconds / ($elapsed - $lastElapsed), 6)
    }
    $lastElapsed = $elapsed
    $lastTimes = if ($read -eq $members.Count) { $times } else { @{} }
    $gpu = Get-GpuCommittedBytes -ProcessIds $processIds
    $gpuValue = if ($null -eq $gpu) { '' } else { $gpu }
    [pscustomobject]@{
        elapsed_s = [math]::Round($elapsed, 3)
        cpu_cores = $cores
        processes = $processIds.Count
        processes_read = $read
        private_bytes = $privateBytes
        working_set_bytes = $workingSetBytes
        gpu_committed_bytes = $gpuValue
    }
    if ($index + 1 -lt $Samples) {
        Start-Sleep -Milliseconds ([int]($IntervalSeconds * 1000))
    }
}

if ($Output) {
    $rows | Export-Csv -LiteralPath $Output -NoTypeInformation -Encoding utf8
} else {
    $rows | ConvertTo-Csv -NoTypeInformation
}
