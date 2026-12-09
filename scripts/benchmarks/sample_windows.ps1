#!/usr/bin/env pwsh
# SPDX-License-Identifier: GPL-3.0-only

# Sample the Windows process tree's private bytes and working set. GPU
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
        Select-Object ProcessId, ParentProcessId, Name
    $children = @{}
    foreach ($process in $processes) {
        $parent = [int]$process.ParentProcessId
        if (-not $children.ContainsKey($parent)) {
            $children[$parent] = [System.Collections.Generic.List[int]]::new()
        }
        $children[$parent].Add([int]$process.ProcessId)
    }
    $seen = [System.Collections.Generic.HashSet[int]]::new()
    $pending = [System.Collections.Generic.Queue[int]]::new()
    foreach ($root in $Roots) {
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
        foreach ($sample in $samples) {
            if ($sample.InstanceName -match 'pid_(\d+)') {
                $samplePid = [int]$Matches[1]
                if ($ProcessIds -contains $samplePid) {
                    $total += [int64]$sample.CookedValue
                }
            }
        }
        return $total
    } catch {
        return $null
    }
}

$clock = [System.Diagnostics.Stopwatch]::StartNew()
$rows = foreach ($index in 0..($Samples - 1)) {
    $members = Get-ProcessMembers -Roots $RootProcessId
    if (-not $members) {
        throw "no visible process tree for roots: $($RootProcessId -join ',')"
    }
    $processIds = @($members | ForEach-Object { [int]$_.ProcessId })
    $privateBytes = [int64]0
    $workingSetBytes = [int64]0
    $read = 0
    foreach ($processId in $processIds) {
        try {
            $process = Get-Process -Id $processId -ErrorAction Stop
            $privateBytes += $process.PrivateMemorySize64
            $workingSetBytes += $process.WorkingSet64
            $read++
        } catch {
            # A worker can exit while the tree is sampled.
        }
    }
    $gpu = Get-GpuCommittedBytes -ProcessIds $processIds
    $gpuValue = if ($null -eq $gpu) { '' } else { $gpu }
    [pscustomobject]@{
        elapsed_s = [math]::Round($clock.Elapsed.TotalSeconds, 3)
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
