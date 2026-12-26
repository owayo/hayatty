# The wrappers exist only in the child PowerShell process. Keep the user's prompt and editor.
$global:HayattyPrompt = $function:prompt
$global:HayattyReadLine = $function:PSConsoleHostReadLine
$global:HayattyImageVariables = @()
function global:Enable-HayattyImagePreview([string]$line) {
    # Only offer image support to a direct invocation. Do not export it to a
    # pipeline, a nested command, a second statement or another terminal.
    if ($env:TMUX -or $env:STY -or $line -notmatch '^\s*claude(?:\.exe|\.cmd|\.ps1)?(?:\s|$)') { return }
    $tokens = $errors = $null
    $tree = [System.Management.Automation.Language.Parser]::ParseInput($line, [ref]$tokens, [ref]$errors)
    $statements = $tree.EndBlock.Statements
    if ($errors.Count -or $statements.Count -ne 1 -or
        $statements[0] -isnot [System.Management.Automation.Language.PipelineAst] -or
        $statements[0].PipelineElements.Count -ne 1) { return }
    $command = $statements[0].PipelineElements[0]
    if ($command -isnot [System.Management.Automation.Language.CommandAst] -or
        $command.GetCommandName() -notmatch '^claude(?:\.exe|\.cmd|\.ps1)?$') { return }
    foreach ($token in $tokens) {
        if ($token.Kind -in 'DollarParen', 'AtParen', 'LCurly', 'Ampersand' -or
            ($token -is [System.Management.Automation.Language.StringExpandableToken] -and $token.NestedTokens)) { return }
    }
    foreach ($name in 'CLAUDE_CODE_FORCE_TERMINAL_IMAGES', 'CLAUDE_CODE_IMAGE_THUMBNAILS') {
        if (!(Test-Path -LiteralPath "Env:$name")) {
            [Environment]::SetEnvironmentVariable($name, '1')
            $global:HayattyImageVariables += $name
        }
    }
}
function global:prompt {
    $ok = $?
    $code = if ($ok) { 0 } elseif ($LASTEXITCODE) { $LASTEXITCODE } else { 1 }
    if ($global:HayattyImageVariables.Count) {
        foreach ($name in $global:HayattyImageVariables) {
            if ([Environment]::GetEnvironmentVariable($name) -eq '1') {
                Remove-Item -LiteralPath "Env:$name"
            }
        }
        $global:HayattyImageVariables = @()
    }
    $esc = [char]27
    $bel = [char]7
    # Keep the OSC payload ASCII across ConPTY, including for non-ASCII folder names.
    $cwd = [Uri]::EscapeDataString($ExecutionContext.SessionState.Path.CurrentFileSystemLocation.Path)
    [Console]::Write("$esc]133;D;$code$bel$esc]133;A;cwd-uri=$cwd$bel")
    # Writing the marks sets $? to true. Restore a failure without output or an entry in $Error.
    if (!$ok) { Microsoft.PowerShell.Utility\Write-Error 'Previous command failed' -ErrorAction Ignore }
    $p = & $global:HayattyPrompt
    "$p$esc]133;B$bel"
}
if ($global:HayattyReadLine) {
    function global:PSConsoleHostReadLine {
        $line = & $global:HayattyReadLine
        if (![string]::IsNullOrWhiteSpace($line)) {
            if ($line -like '*claude*' -and $global:HayattyKittyGraphics) {
                Enable-HayattyImagePreview $line
            }
            # On screen, the right prompt and the continuation prompts are mixed in with the
            # command. Send the command as well, so that the terminal can tell them apart.
            $url = ''
            if ($line.Length -le 4000) {
                # Windows PowerShell throws on half of a surrogate pair.
                try { $url = ';cmdline_url=' + [Uri]::EscapeDataString($line) } catch {}
                # The terminal ignores a mark of more than 4096 bytes.
                if ($url.Length -gt 4000) { $url = '' }
            }
            [Console]::Write("$([char]27)]133;C$url$([char]7)")
        }
        $line
    }
}

# PSReadLine owns the prediction and the edit buffer. Older versions (including
# Windows PowerShell's inbox module) keep their original key bindings.
if ($global:HayattyReadLine -and (Get-Module PSReadLine) -and
    [Microsoft.PowerShell.PSConsoleReadLine].GetMethod('AcceptSuggestion')) {
    function global:Get-HayattyStepEnd([string]$text, [int]$start) {
        $quote = $null
        $seen = $false
        for ($i = 0; $i -lt $text.Length; $i++) {
            $c = $text[$i]
            if ($c -eq '`' -and $quote -ne "'") {
                $i++
            } elseif ($c -eq '"' -or $c -eq "'") {
                if (!$quote) { $quote = $c } elseif ($quote -eq $c) { $quote = $null }
            } elseif ($i -ge $start -and ($c -eq '/' -or $c -eq '\')) {
                if ($seen) { return $i + 1 }
                continue
            } elseif (!$quote -and [char]::IsWhiteSpace($c)) {
                if ($seen) { return $i }
                continue
            }
            if ($i -ge $start) { $seen = $true }
        }
        return $text.Length
    }

    if ((Get-PSReadLineOption).PredictionSource -eq 'None') {
        Set-PSReadLineOption -PredictionSource History -ErrorAction SilentlyContinue
    }
    if ((Get-Command Set-PSReadLineOption).Parameters.ContainsKey('PredictionViewStyle')) {
        Set-PSReadLineOption -PredictionViewStyle InlineView -ErrorAction SilentlyContinue
    }
    $global:HayattyTab = (Get-PSReadLineKeyHandler -Chord Tab).Function
    Set-PSReadLineKeyHandler -Chord Tab,RightArrow -ScriptBlock {
        param($key, $arg)
        $editor = [Microsoft.PowerShell.PSConsoleReadLine]
        $line = $null
        $cursor = 0
        $editor::GetBufferState([ref]$line, [ref]$cursor)
        if ($cursor -gt 0 -and $cursor -eq $line.Length) {
            $start = $cursor
            $editor::AcceptSuggestion()
            $editor::GetBufferState([ref]$line, [ref]$cursor)
            if ($line.Length -gt $start) {
                if ($key.Key -eq 'RightArrow') {
                    $end = Get-HayattyStepEnd $line $start
                    if ($end -lt $line.Length) {
                        # Keep just the accepted step as a single undoable edit.
                        $editor::Undo()
                        $editor::Insert($line.Substring($start, $end - $start))
                    }
                }
                return
            }
        }
        if ($key.Key -eq 'RightArrow') {
            $editor::ForwardChar($key, $arg)
        } elseif ($global:HayattyTab -eq 'MenuComplete') {
            $editor::MenuComplete($key, $arg)
        } elseif ($global:HayattyTab -eq 'Complete') {
            $editor::Complete($key, $arg)
        } else {
            $editor::TabCompleteNext($key, $arg)
        }
    }
}
