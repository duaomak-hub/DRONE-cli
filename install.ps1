# Installs DRONE on Windows:
#   irm https://raw.githubusercontent.com/duaomak-hub/DRONE-cli/main/install.ps1 | iex
#
# $env:DRONE_INSTALL_DIR  where to put the program (default: %LOCALAPPDATA%\Programs\drone)
# $env:DRONE_VERSION      a release tag such as v0.1.0 (default: the latest)

& {
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $repo = 'https://github.com/duaomak-hub/DRONE-cli'
    $dir = if ($env:DRONE_INSTALL_DIR) { $env:DRONE_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'Programs\drone' }
    $url = if ($env:DRONE_DOWNLOAD_URL) { $env:DRONE_DOWNLOAD_URL }
        elseif ($env:DRONE_VERSION) { "$repo/releases/download/$env:DRONE_VERSION" }
        else { "$repo/releases/latest/download" }
    $file = 'drone-x86_64-pc-windows-msvc.zip'
    $temp = Join-Path ([IO.Path]::GetTempPath()) ('drone-' + [Guid]::NewGuid())
    New-Item -ItemType Directory -Force $temp, $dir | Out-Null
    $exe = Join-Path $dir 'drone.exe'

    try {
        $sums = Join-Path $temp 'SHA256SUMS'
        $found = $true
        try { Invoke-WebRequest -UseBasicParsing "$url/SHA256SUMS" -OutFile $sums } catch { $found = $false }

        if ($found) {
            Write-Host "Downloading $file"
            $zip = Join-Path $temp $file
            Invoke-WebRequest -UseBasicParsing "$url/$file" -OutFile $zip
            $line = Get-Content $sums | Where-Object { ($_ -split '\s+\*?')[1] -eq $file }
            $want = ("$line" -split '\s+')[0]
            $have = (Get-FileHash $zip -Algorithm SHA256).Hash
            if (-not $want -or $want -ne $have) { throw "The checksum of $file is wrong; nothing was installed." }
            Expand-Archive $zip $temp -Force
            $new = Join-Path $temp 'drone.exe'
        } elseif (Get-Command cargo -ErrorAction SilentlyContinue) {
            Write-Host 'There is no ready-made release, so DRONE is being built from source.'
            $root = Join-Path $temp 'root'
            $tag = if ($env:DRONE_VERSION) { @('--tag', $env:DRONE_VERSION) } else { @() }
            cargo install --locked --git $repo @tag --root $root drone-cli
            if ($LASTEXITCODE) { throw 'The build failed.' }
            $new = Join-Path $root 'bin\drone.exe'
        } else {
            throw 'No release was found. Install Rust from https://rustup.rs and run this again to build from source.'
        }

        # Windows can not overwrite a program that is running, but it can rename it.
        $old = "$exe.old"
        if (Test-Path $old) { Remove-Item $old -Force -ErrorAction SilentlyContinue }
        if (Test-Path $exe) { Move-Item $exe $old -Force }
        Move-Item $new $exe -Force
        if (Test-Path $old) { Remove-Item $old -Force -ErrorAction SilentlyContinue }
    } finally {
        Remove-Item $temp -Recurse -Force -ErrorAction SilentlyContinue
    }

    Write-Host "Installed DRONE to $exe"
    $path = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($path -split ';') -notcontains $dir) {
        [Environment]::SetEnvironmentVariable('Path', (@($path -split ';' | Where-Object { $_ }) + $dir) -join ';', 'User')
        Write-Host 'Added it to your PATH. Terminals that are already open need a restart to see it.'
    }
    if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }
    Write-Host "Run 'drone' in a project to start."
}
