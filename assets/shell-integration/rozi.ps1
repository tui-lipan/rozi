# rozi shell integration for PowerShell (cross-platform plan Phase 8).
#
# Emits OSC 7 and OSC 9;9 (cwd), OSC 133 A/B/C/D (command lifecycle), and a rozi-namespaced
# OSC 133 `rozi_exe=` parameter carrying only the executable basename - never a full command
# line - so rozi's smart focus and pane-runtime-state tracking work without process inspection,
# which on Windows reads only which agent a pane runs.
#
# Loaded by rozi itself via `-NoExit -Command ". ([ScriptBlock]::Create(...))"`, which runs *after*
# the user's `$PROFILE` and works under every execution policy without weakening it, so every prompt
# customization and PSReadLine setting is already in place and gets wrapped rather than replaced.
# No dotfile and no registry key is ever modified. Also safe to dot-source from `$PROFILE` by hand
# (see docs/terminal.md) for shells rozi did not launch; sourcing it twice is a no-op.
#
# Compatible with Windows PowerShell 5.1 (hence `[char]0x1b` rather than the `` `e `` escape, which
# only exists in PowerShell 6+).

if ($env:ROZI_SHELL_INTEGRATION_LOADED) {
    return
}
# Not an interactive session (`-Command`/`-File`, or a rozi `command_shell` runner): there is no
# prompt to instrument and no user to instrument it for.
if (-not [Environment]::UserInteractive -or $null -eq $Host.UI.RawUI) {
    return
}
$env:ROZI_SHELL_INTEGRATION_LOADED = "1"

$Global:__roziEsc = [char]0x1b

function Global:__rozi_emit([string] $Body) {
    # `Write-Host -NoNewline` writes straight to the host without disturbing the pipeline, which is
    # what a prompt function needs: returning the string would print it as prompt text.
    Write-Host -NoNewline ($Global:__roziEsc + $Body + $Global:__roziEsc + '\')
}

# Percent-encode everything outside the URI-unreserved set, matching the framework's decoder.
function Global:__rozi_urlencode([string] $Value, [string] $Keep = '') {
    $builder = [System.Text.StringBuilder]::new()
    foreach ($byte in [System.Text.Encoding]::UTF8.GetBytes($Value)) {
        $char = [char] $byte
        if (($char -match '[A-Za-z0-9._~-]') -or ($Keep.Length -gt 0 -and $Keep.Contains($char))) {
            [void] $builder.Append($char)
        }
        else {
            [void] $builder.AppendFormat('%{0:X2}', $byte)
        }
    }
    return $builder.ToString()
}

function Global:__rozi_cwd() {
    # `$PWD` can point at a non-filesystem PowerShell drive (Registry::, Cert:, …). Those have no
    # meaningful working directory for a pane to inherit, so report nothing rather than a path that
    # would fail `Command::current_dir`.
    if ($PWD.Provider.Name -ne 'FileSystem') {
        return
    }
    $path = $PWD.ProviderPath

    # OSC 9;9 carries the native path verbatim - the form Windows terminals and rozi's own
    # observer prefer, with no encoding to get wrong.
    __rozi_emit "]9;9;$path"

    # OSC 7 carries the same directory as a `file://` URI for parity with the Unix integrations.
    # A Windows drive path becomes an absolute URI path by prefixing a slash and flipping the
    # separators: `C:\Users\x` -> `file:///C:/Users/x`.
    $uriPath = '/' + ($path -replace '\\', '/')
    $encoded = __rozi_urlencode $uriPath '/:'
    __rozi_emit "]7;file://$encoded"
}

# Wrap - never replace - the prompt the user's `$PROFILE` (or a prompt theme like oh-my-posh or
# Starship) already installed. The original is captured once and invoked from inside the wrapper.
if (-not $Global:__roziOriginalPrompt) {
    $Global:__roziOriginalPrompt = $function:Prompt
}

function Global:Prompt() {
    # Capture both status sources before anything else runs and clobbers them. `$?` covers cmdlets
    # and script failures; `$LASTEXITCODE` covers native executables, which is the case that
    # actually carries an interesting number.
    $succeeded = $?
    $lastExit = $LASTEXITCODE

    if ($Global:__roziRanCommand) {
        $code = if ($succeeded) { 0 } elseif ($null -ne $lastExit) { $lastExit } else { 1 }
        __rozi_emit "]133;D;$code"
        # A crashed foreground TUI can leave its alternate screen and input modes active. Restore
        # shell-safe modes before the prompt; PSReadLine can then enable what it actually uses.
        #
        # ConPTY treats `?1049l` as a saved-cursor restore even when no alternate screen is active.
        # Its startup cursor is row 1, so emitting this after every command makes PowerShell redraw
        # each prompt over the first line. Keep the recovery on direct-VT platforms, but leave
        # alternate-screen recovery to ConPTY on Windows.
        if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
            Write-Host -NoNewline ($Global:__roziEsc + '[?1049l')
        }
        Write-Host -NoNewline ($Global:__roziEsc + '[?1000l' +
            $Global:__roziEsc + '[?1002l' +
            $Global:__roziEsc + '[?1003l' + $Global:__roziEsc + '[?1004l' +
            $Global:__roziEsc + '[?1005l' + $Global:__roziEsc + '[?1006l' +
            $Global:__roziEsc + '[?2004l' + $Global:__roziEsc + '[?1l' +
            $Global:__roziEsc + '>')
        $Global:__roziRanCommand = $false
    }
    __rozi_cwd
    __rozi_emit ']2;PowerShell'
    __rozi_emit ']133;A'

    $rendered = & $Global:__roziOriginalPrompt

    # `B` marks the end of the prompt and the start of the input area, so it must be the very last
    # thing emitted - hence appending it to the prompt string rather than writing it out here.
    return "$rendered$($Global:__roziEsc)]133;B$($Global:__roziEsc)\"
}

# `C` (a command is about to execute) has no hook of its own. PSReadLine routes every interactive
# line through `PSConsoleHostReadLine`, so wrapping that gives us the accepted command line at
# exactly the right moment: after the user pressed Enter, before the shell runs it.
if (Get-Module -Name PSReadLine) {
    if (-not $Global:__roziOriginalReadLine) {
        $Global:__roziOriginalReadLine = $function:PSConsoleHostReadLine
    }

    function Global:PSConsoleHostReadLine() {
        $line = & $Global:__roziOriginalReadLine

        # Only the executable's basename ever leaves this shell - never arguments, never the full
        # command line. Treat the terminal as an untrusted channel and the user's command line as
        # theirs alone.
        $exe = ($line -split '\s+', 2)[0]
        $exe = $exe.Trim('"', "'")
        if ($exe) {
            $exe = [System.IO.Path]::GetFileName($exe)
        }

        $Global:__roziRanCommand = $true
        if ($exe) {
            __rozi_emit "]133;C;rozi_exe=$(__rozi_urlencode $exe)"
        }
        else {
            __rozi_emit ']133;C'
        }
        return $line
    }
}
