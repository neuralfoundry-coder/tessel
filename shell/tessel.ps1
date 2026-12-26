# Tessel shell integration for Windows PowerShell 5.1 and PowerShell 7.
#
# The host passes this text in an environment variable and runs it with
# `-NoExit -Command`, after the user's profile. No script file is executed, so the
# execution policy does not matter. Lines that hold only a comment are stripped.
#
# Marks: OSC 133 A (prompt), B (input), C (output), D;<exit>; OSC 633;E;<command>;
# OSC 9;9;"<cwd>". PowerShell 5.1 has no `e escape, hence [char]27.

Remove-Item Env:TESSEL_SHELL_INTEGRATION -ErrorAction Ignore

if ($ExecutionContext.SessionState.LanguageMode -eq 'FullLanguage' -and
    -not (Test-Path Variable:global:__tessel)) {

    $global:__tessel = @{
        Osc      = [string][char]27 + ']'
        End      = [string][char]7
        Prompt   = $function:prompt
        ReadLine = $null
        # A command was accepted since the last prompt.
        Ran      = $false
        # $LASTEXITCODE and the newest error when that command started.
        Native   = $null
        Error    = $null
        History  = 0
    }
    if (Test-Path Function:PSConsoleHostReadLine) {
        $global:__tessel.ReadLine = $function:PSConsoleHostReadLine
        # Shift+Enter, which arrives as Alt+Enter, breaks the line instead of running it.
        Set-PSReadLineKeyHandler -Chord Alt+Enter -Function AddLine -ErrorAction Ignore
    }

    function global:prompt {
        # Must stay first: every statement overwrites $?.
        $ok = $?
        Set-StrictMode -Off
        $t = $global:__tessel
        $native = $global:LASTEXITCODE
        $marks = ''

        if (-not $t.ReadLine) {
            # Without PSReadLine only the history tells that a command ran.
            $last = Get-History -Count 1
            if ($last -and $last.Id -ne $t.History) {
                $t.History = $last.Id
                $t.Ran = $true
            }
        }
        if ($t.Ran) {
            $t.Ran = $false
            $code = 0
            if (-not $ok) {
                # $LASTEXITCODE may be left over from an earlier program. Trust it
                # if it changed, or if the failure recorded no PowerShell error.
                $code = 1
                $newest = $global:Error[0]
                if ($native -and (
                        $native -ne $t.Native -or
                        [object]::ReferenceEquals($newest, $t.Error) -or
                        "$($newest.FullyQualifiedErrorId)" -match '^(NativeCommand|ProgramExitedWithNonZeroCode)')) {
                    $code = $native
                }
            }
            $marks += $t.Osc + "133;D;$code" + $t.End
        }

        $here = $ExecutionContext.SessionState.Path.CurrentLocation
        if ($here.Provider.Name -eq 'FileSystem') {
            $marks += $t.Osc + '9;9;"' + $here.ProviderPath + '"' + $t.End
        }
        # Written before the user's prompt runs, because it may print directly.
        # The host UI is Unicode, unlike [Console] under a legacy code page.
        $Host.UI.Write($marks + $t.Osc + '133;A' + $t.End)

        try {
            # Let the user's prompt see the $? of the last command.
            if (-not $ok) { Write-Error 'x' -ErrorAction Ignore }
            $text = & $t.Prompt
        } catch {
            $text = $null
        }
        # Same rules as the console host: the last object counts, else 'PS>'.
        $text = "$(@($text)[-1])"
        if (-not $text) { $text = 'PS>' }
        $text + $t.Osc + '133;B' + $t.End
    }

    if ($global:__tessel.ReadLine) {
        function global:PSConsoleHostReadLine {
            # Must stay first: PSReadLine reads $? too.
            $line = & $global:__tessel.ReadLine
            Set-StrictMode -Off
            $t = $global:__tessel
            $text = "$line"
            if ($text.Trim()) {
                $marks = ''
                if ($text.Length -le 16384) {
                    $safe = [regex]::Replace($text, '[\x00-\x1f\\;\x7f-\x9f]', {
                            param($m)
                            if ($m.Value -eq '\') { '\\' } else { '\x{0:x2}' -f [int][char]$m.Value }
                        })
                    $marks = $t.Osc + '633;E;' + $safe + $t.End
                }
                $Host.UI.Write($marks + $t.Osc + '133;C' + $t.End)
                $t.Native = $global:LASTEXITCODE
                $t.Error = $global:Error[0]
                $t.Ran = $true
            }
            $line
        }
    }
}
