[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)]
  [ValidateSet("x86_64-pc-windows-msvc", "aarch64-pc-windows-msvc")]
  [string]$Target,

  [string]$DistDirectory,

  [string]$FlatDirectory
)

$ErrorActionPreference = "Stop"
Set-StrictMode -Version Latest

if ([string]::IsNullOrWhiteSpace($DistDirectory) -eq [string]::IsNullOrWhiteSpace($FlatDirectory)) {
  throw "Pass exactly one of -DistDirectory or -FlatDirectory."
}

function Find-DumpbinUnderMsvcRoot {
  param(
    [string]$MsvcRoot,
    [string[]]$HostRelPaths
  )

  if ([string]::IsNullOrWhiteSpace($MsvcRoot) -or -not (Test-Path -LiteralPath $MsvcRoot -PathType Container)) {
    return $null
  }

  $versions = @(Get-ChildItem -LiteralPath $MsvcRoot -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending)
  foreach ($ver in $versions) {
    foreach ($rel in $HostRelPaths) {
      $candidate = Join-Path $ver.FullName $rel
      if (Test-Path -LiteralPath $candidate -PathType Leaf) {
        return $candidate
      }
    }
  }

  return $null
}

function Resolve-DumpbinPath {
  $onPath = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
  if ($null -ne $onPath) {
    return $onPath.Source
  }

  $hostRelPaths = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") {
    @(
      "bin\Hostarm64\arm64\dumpbin.exe",
      "bin\Hostarm64\x64\dumpbin.exe",
      "bin\Hostx64\arm64\dumpbin.exe",
      "bin\Hostx64\x64\dumpbin.exe",
      "bin\Hostx86\x86\dumpbin.exe"
    )
  } else {
    @(
      "bin\Hostx64\x64\dumpbin.exe",
      "bin\Hostx64\arm64\dumpbin.exe",
      "bin\Hostx86\x64\dumpbin.exe",
      "bin\Hostx86\x86\dumpbin.exe"
    )
  }

  if (-not [string]::IsNullOrWhiteSpace($env:VCToolsInstallDir)) {
    foreach ($rel in $hostRelPaths) {
      $candidate = Join-Path $env:VCToolsInstallDir $rel
      if (Test-Path -LiteralPath $candidate -PathType Leaf) {
        return $candidate
      }
    }
  }

  # Direct filesystem discovery first avoids slow or broken vswhere.exe COM
  # lookups on Windows ARM64 runners while matching standard Visual Studio and
  # Build Tools layouts (VS 2022 / VS 18 / BuildTools).
  $directRoots = @(
    "$env:ProgramFiles\Microsoft Visual Studio",
    "${env:ProgramFiles(x86)}\Microsoft Visual Studio",
    "C:\BuildTools"
  )
  foreach ($base in $directRoots) {
    if ([string]::IsNullOrWhiteSpace($base) -or -not (Test-Path -LiteralPath $base -PathType Container)) {
      continue
    }
    $found = Find-DumpbinUnderMsvcRoot -MsvcRoot (Join-Path $base "VC\Tools\MSVC") -HostRelPaths $hostRelPaths
    if ($null -ne $found) {
      return $found
    }
    $msvcRoots = @(
      Get-Item -Path (Join-Path $base "*\*\VC\Tools\MSVC"), (Join-Path $base "*\VC\Tools\MSVC") -ErrorAction SilentlyContinue |
        Where-Object { $_.PSIsContainer } |
        Sort-Object FullName -Descending
    )
    foreach ($root in $msvcRoots) {
      $found = Find-DumpbinUnderMsvcRoot -MsvcRoot $root.FullName -HostRelPaths $hostRelPaths
      if ($null -ne $found) {
        return $found
      }
    }
  }

  $vswhereCandidates = @(
    "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe",
    "$env:ProgramFiles\Microsoft Visual Studio\Installer\vswhere.exe"
  )
  foreach ($vswhere in $vswhereCandidates) {
    if ([string]::IsNullOrWhiteSpace($vswhere) -or -not (Test-Path -LiteralPath $vswhere -PathType Leaf)) {
      continue
    }
    $vsInstalls = @(& $vswhere -all -prerelease -products * -sort -property installationPath)
    if ($LASTEXITCODE -eq 0) {
      foreach ($vsInstall in $vsInstalls) {
        if ([string]::IsNullOrWhiteSpace($vsInstall)) { continue }
        $found = Find-DumpbinUnderMsvcRoot -MsvcRoot (Join-Path $vsInstall "VC\Tools\MSVC") -HostRelPaths $hostRelPaths
        if ($null -ne $found) {
          return $found
        }
      }
    }
  }

  $linkOnPath = Get-Command link.exe -ErrorAction SilentlyContinue
  if ($null -ne $linkOnPath) {
    $sibling = Join-Path (Split-Path -Parent $linkOnPath.Source) "dumpbin.exe"
    if (Test-Path -LiteralPath $sibling -PathType Leaf) {
      return $sibling
    }
  }

  throw "dumpbin.exe was not found via PATH, VCToolsInstallDir, standard Visual Studio directories, or vswhere.exe."
}

function Resolve-RequiredBinaries {
  param(
    [string]$TargetTriple,
    [string]$DistDir,
    [string]$FlatDir
  )

  if (-not [string]::IsNullOrWhiteSpace($FlatDir)) {
    $root = (Resolve-Path -LiteralPath $FlatDir).Path
    $names = @("neomacs.exe", "neomacsclient.exe", "runneomacs.exe", "cmdproxy.exe")
    $resolved = @()
    foreach ($name in $names) {
      $full = Join-Path $root $name
      if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
        throw "missing required packaged binary: $full"
      }
      $resolved += $full
    }
    return $resolved
  }

  $dist = (Resolve-Path -LiteralPath $DistDir).Path
  $pkgDirs = @(Get-ChildItem -LiteralPath $dist -Directory | Where-Object { $_.Name -like "neomacs-*-$TargetTriple" })
  if ($pkgDirs.Count -ne 1) {
    throw "expected exactly one staged package directory matching neomacs-*-$TargetTriple in $dist; found $($pkgDirs.Count)"
  }
  $pkgRoot = $pkgDirs[0].FullName

  $binNames = @("neomacs.exe", "neomacsclient.exe", "runneomacs.exe")
  $resolved = @()
  foreach ($name in $binNames) {
    $full = Join-Path (Join-Path $pkgRoot "bin") $name
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) {
      throw "missing required staged binary: $full"
    }
    $resolved += $full
  }

  $libexecRoot = Join-Path $pkgRoot "libexec\neomacs"
  $cmdproxyMatches = @(Get-ChildItem -LiteralPath $libexecRoot -Filter "cmdproxy.exe" -Recurse -File | Where-Object {
    $_.Directory.Name -eq $TargetTriple
  })
  if ($cmdproxyMatches.Count -ne 1) {
    throw "expected exactly one staged cmdproxy.exe under $libexecRoot for $TargetTriple; found $($cmdproxyMatches.Count)"
  }
  $resolved += $cmdproxyMatches[0].FullName

  return $resolved
}

function Get-PeImportedDlls {
  param(
    [string]$DumpbinPath,
    [string]$BinaryPath
  )

  $lines = @(& $DumpbinPath /nologo /dependents $BinaryPath)
  if ($LASTEXITCODE -ne 0) {
    $detail = ($lines -join "`n")
    throw "dumpbin /dependents failed for $BinaryPath (exit $LASTEXITCODE):`n$detail"
  }

  $inDeps = $false
  $sawDepsSection = $false
  $dlls = New-Object System.Collections.Generic.List[string]
  foreach ($rawLine in $lines) {
    $line = [string]$rawLine
    if ($line -match '^\s*Image has the following (?:delay load )?dependencies:\s*$') {
      $inDeps = $true
      $sawDepsSection = $true
      continue
    }
    if ($line -match '^\s*Summary\s*$') {
      $inDeps = $false
      continue
    }
    if ($inDeps) {
      $trimmed = $line.Trim()
      if ($trimmed -match '^[^\s]+\.dll$') {
        $dlls.Add($trimmed)
      }
    }
  }

  if (-not $sawDepsSection -or $dlls.Count -eq 0) {
    $detail = ($lines -join "`n")
    throw "failed to parse PE dependencies from dumpbin output for ${BinaryPath}:`n$detail"
  }

  return @($dlls)
}

function Get-PeImports {
  param(
    [string]$DumpbinPath,
    [string]$BinaryPath
  )

  $lines = @(& $DumpbinPath /nologo /imports $BinaryPath)
  if ($LASTEXITCODE -ne 0) {
    $detail = ($lines -join "`n")
    throw "dumpbin /imports failed for $BinaryPath (exit $LASTEXITCODE):`n$detail"
  }

  $imports = New-Object System.Collections.Generic.List[string]
  $currentDll = $null
  $sawImportSection = $false
  foreach ($rawLine in $lines) {
    $line = [string]$rawLine
    if ($line -match '^\s*Section contains the following imports:\s*$') {
      $sawImportSection = $true
      continue
    }
    if ($line -match '^\s{4}([^\s]+\.dll)\s*$') {
      $currentDll = $matches[1]
      continue
    }
    if ($null -ne $currentDll -and $line -match '^\s+[0-9A-Fa-f]+\s+([^\s]+)\s*$') {
      $imports.Add("$currentDll`t$($matches[1])")
    }
  }

  if (-not $sawImportSection -or $imports.Count -eq 0) {
    $detail = ($lines -join "`n")
    throw "failed to parse PE imports from dumpbin output for ${BinaryPath}:`n$detail"
  }

  return @($imports)
}

# Forbidden Visual C++ Redistributable / debug CRT DLLs.
# Windows 10+ OS-supplied UCRT API sets (`api-ms-win-crt-*`) are permitted;
# the main executable resolves the Universal CRT dynamically through them so
# native modules share its file-descriptor table and can detect the host CRT.
$forbiddenPatterns = @(
  '^vcruntime\d*(_\d+)?d?\.dll$',
  '^msvcp\d+(_\d+|_atomic_wait|_codecvt_ids)?d?\.dll$',
  '^msvcr\d+d?\.dll$',
  '^concrt\d+d?\.dll$',
  '^vccorlib\d+d?\.dll$',
  '^vcomp\d+d?\.dll$',
  '^ucrtbased\.dll$',
  '^ucrtbase-redist.*\.dll$'
)

# Shared UCRT providers recognized by Windows native modules (Ghostel scans the
# host executable's imports for `_dup` from one of these DLLs to locate the
# CRT file-descriptor table used by `open_channel`). Keep the UCRT dynamic:
# modules call `ucrtbase.dll`'s `_write`/`_close`, so the host must share its
# descriptor table and advertise the import; a static UCRT removes both
# (issue #994). `msvcrt.dll` is intentionally not accepted here because this
# executable links the UCRT.
$sharedUcrtProviderPatterns = @(
  '^ucrtbase\.dll$',
  '^api-ms-win-crt-.+\.dll$'
)

$dumpbin = Resolve-DumpbinPath
Write-Host "CRT import contract ($Target): dumpbin=$dumpbin"

$binaries = @(Resolve-RequiredBinaries -TargetTriple $Target -DistDir $DistDirectory -FlatDir $FlatDirectory)
$violations = New-Object System.Collections.Generic.List[string]

foreach ($binary in $binaries) {
  $item = Get-Item -LiteralPath $binary
  $dlls = @(Get-PeImportedDlls -DumpbinPath $dumpbin -BinaryPath $binary)
  Write-Host ("  {0} ({1:N0} bytes): {2}" -f $item.Name, $item.Length, ($dlls -join ", "))
  foreach ($dll in $dlls) {
    foreach ($pattern in $forbiddenPatterns) {
      if ($dll -imatch $pattern) {
        $violations.Add("$($item.Name) imports forbidden VC++ runtime DLL '$dll' (matched $pattern)")
        break
      }
    }
  }
  if ($item.Name -ieq "neomacs.exe") {
    $imports = @(Get-PeImports -DumpbinPath $dumpbin -BinaryPath $binary)
    $hasSharedDup = $false
    foreach ($entry in $imports) {
      $dll, $symbol = $entry -split "`t", 2
      if ($symbol -ine "_dup") { continue }
      foreach ($pattern in $sharedUcrtProviderPatterns) {
        if ($dll -imatch $pattern) {
          $hasSharedDup = $true
          break
        }
      }
      if ($hasSharedDup) { break }
    }
    if (-not $hasSharedDup) {
      $violations.Add("neomacs.exe must import '_dup' from a shared UCRT DLL (ucrtbase.dll or api-ms-win-crt-*.dll) so native modules can detect the UCRT and share the open_channel descriptor table")
    }
  }
}

if ($violations.Count -gt 0) {
  $summary = ($violations -join "`n  - ")
  throw "Windows CRT import contract FAILED for ${Target}:`n  - $summary"
}

Write-Host "CRT import contract PASSED ($Target): $($binaries.Count) binaries checked, 0 forbidden VC++ runtime DLL imports, shared UCRT _dup import present in neomacs.exe."
