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

    $setupAsset = $release.assets | Where-Object { $_.name -like 'Gonavo-Setup-*-x64.exe' } | Select-Object -First 1
    $zipAsset = $release.assets | Where-Object { $_.name -like '*x86_64-pc-windows-msvc.zip' } | Select-Object -First 1
    $asset = if ($setupAsset) { $setupAsset } else { $zipAsset }
    if (-not $asset) {
        throw "Release $tag does not contain a Windows x64 installer."
    }
    $sumAsset = $release.assets | Where-Object { $_.name -eq 'SHA256SUMS.txt' } | Select-Object -First 1

    $stage = Join-Path ([IO.Path]::GetTempPath()) ("gonavo-install-" + [Guid]::NewGuid().ToString('N'))
    $downloadPath = Join-Path $stage $asset.name
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    try {
        Write-Host "Downloading Gonavo $tag ($($asset.name))..." -ForegroundColor Cyan
        Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $downloadPath -Headers $headers -UseBasicParsing

        if ($sumAsset) {
            $sumPath = Join-Path $stage 'SHA256SUMS.txt'
            Invoke-WebRequest -Uri $sumAsset.browser_download_url -OutFile $sumPath -Headers $headers -UseBasicParsing
            $expectedLine = Get-Content $sumPath | Where-Object { $_ -match [Regex]::Escape($asset.name) } | Select-Object -First 1
            if ($expectedLine) {
                $expectedHash = ($expectedLine.Trim() -split '\s+')[0].ToLowerInvariant()
                $actualHash = (Get-FileHash -Path $downloadPath -Algorithm SHA256).Hash.ToLowerInvariant()
                if ($actualHash -ne $expectedHash) {
                    throw "SHA-256 checksum mismatch for $($asset.name)."
                }
                Write-Host 'SHA-256 checksum verified.' -ForegroundColor Green
            }
        }

        if ($setupAsset) {
            Write-Host "Installing Gonavo $tag..." -ForegroundColor Cyan
            $proc = Start-Process -FilePath $downloadPath -ArgumentList '/VERYSILENT /NORESTART /CLOSEAPPLICATIONS' -Verb RunAs -Wait -PassThru
            if ($proc.ExitCode -ne 0) {
                throw "Gonavo Setup exited with code $($proc.ExitCode)."
            }
        } else {
            $extract = Join-Path $stage 'files'
            New-Item -ItemType Directory -Force -Path $extract | Out-Null
            Expand-Archive -LiteralPath $downloadPath -DestinationPath $extract -Force
            $cli = Join-Path $extract 'gonavo.exe'
            $launcher = Join-Path $extract 'gonavo-launcher.exe'
            if (-not (Test-Path $cli) -or -not (Test-Path $launcher)) {
                throw 'Downloaded archive is missing Gonavo executables.'
            }
            Write-Host 'Requesting administrator permission (UAC) to install Gonavo...' -ForegroundColor Yellow
            $proc = Start-Process -FilePath $cli -ArgumentList 'install' -WorkingDirectory $extract -Verb RunAs -Wait -PassThru
            if ($proc.ExitCode -ne 0) {
                throw "gonavo.exe install exited with code $($proc.ExitCode)."
            }
        }

        Write-Host "Gonavo $tag installed successfully. Press Alt+Space to start searching." -ForegroundColor Green
        Write-Host 'Privacy: Gonavo sends plain searches to Google for web suggestions and checks GitHub for updates once a day.'
        Write-Host "To turn both off for your account, run: & `"$env:ProgramFiles\Gonavo\gonavo.exe`" disable web-suggestions update-check"
        Write-Host 'Full privacy policy: https://github.com/qivarnq3g/gonavo#privacy'
    } finally {
        Remove-Item -Path $stage -Recurse -Force -ErrorAction SilentlyContinue
    }
}

Install-Gonavo
