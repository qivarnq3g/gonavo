$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Install-Gonavo {
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw 'Gonavo requires 64-bit Windows (x64).'
    }

    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    } catch {}

    $repo = 'qivarnq3g/gonavo'
    $apiUrl = "https://api.github.com/repos/$repo/releases/latest"
    $headers = @{
        'User-Agent' = 'Gonavo-Installer'
        'Accept'     = 'application/vnd.github+json'
    }

    Write-Host 'Checking latest Gonavo release on GitHub...' -ForegroundColor Cyan
    $release = Invoke-RestMethod -Uri $apiUrl -Headers $headers -UseBasicParsing
    $tag = [string]$release.tag_name
    if (-not $tag) {
        throw 'Could not determine the latest release tag.'
    }

    $zipAsset = $release.assets | Where-Object { $_.name -like '*x86_64-pc-windows-msvc.zip' } | Select-Object -First 1
    if (-not $zipAsset) {
        throw "Release $tag does not contain a Windows x64 archive."
    }
    $sumAsset = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1

    $stage = Join-Path ([IO.Path]::GetTempPath()) ("gonavo-install-" + [Guid]::NewGuid().ToString('N'))
    $extract = Join-Path $stage 'files'
    $zipPath = Join-Path $stage $zipAsset.name
    New-Item -ItemType Directory -Force -Path $extract | Out-Null

    try {
        Write-Host "Downloading Gonavo $tag..." -ForegroundColor Cyan
        Invoke-WebRequest -Uri $zipAsset.browser_download_url -OutFile $zipPath -Headers $headers -UseBasicParsing

        if ($sumAsset) {
            $sumPath = Join-Path $stage 'SHA256SUMS.txt'
            Invoke-WebRequest -Uri $sumAsset.browser_download_url -OutFile $sumPath -Headers $headers -UseBasicParsing
            $expectedLine = Get-Content $sumPath | Where-Object { $_ -match [Regex]::Escape($zipAsset.name) } | Select-Object -First 1
            if ($expectedLine) {
                $expectedHash = ($expectedLine.Trim() -split '\s+')[0].ToLowerInvariant()
                $actualHash = (Get-FileHash -Path $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
                if ($actualHash -ne $expectedHash) {
                    throw "SHA-256 checksum mismatch for $($zipAsset.name)."
                }
                Write-Host 'SHA-256 checksum verified.' -ForegroundColor Green
            }
        }

        Expand-Archive -LiteralPath $zipPath -DestinationPath $extract -Force
        $cli = Join-Path $extract 'gonavo.exe'
        $launcher = Join-Path $extract 'gonavo-launcher.exe'
        if (-not (Test-Path $cli) -or -not (Test-Path $launcher)) {
            throw 'Downloaded archive is missing Gonavo executables.'
        }

        $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
        $principal = New-Object Security.Principal.WindowsPrincipal($identity)
        $isAdmin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

        if ($isAdmin) {
            Write-Host "Installing Gonavo $tag..." -ForegroundColor Cyan
            & $cli install
            if ($LASTEXITCODE -ne 0) {
                throw "gonavo.exe install exited with code $LASTEXITCODE."
            }
        } else {
            Write-Host 'Requesting administrator permission (UAC) to install Gonavo...' -ForegroundColor Yellow
            $proc = Start-Process -FilePath $cli -ArgumentList 'install' -WorkingDirectory $extract -Verb RunAs -Wait -PassThru
            if ($proc.ExitCode -ne 0) {
                throw "gonavo.exe install exited with code $($proc.ExitCode)."
            }
        }

        Write-Host "Gonavo $tag installed successfully. Press Alt+Space to start searching." -ForegroundColor Green
    } finally {
        Remove-Item -Path $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Install-Gonavo
