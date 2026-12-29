# App control policies run scripts in a constrained mode without method calls. The marks need them,
# and PowerShell shows "PS>" in place of a prompt that fails.
if ($ExecutionContext.SessionState.LanguageMode -ne 'FullLanguage') { return }
# The wrappers exist only in the child PowerShell process. Keep the user's prompt and editor.
$global:HayattyImageVariables = @()
$global:HayattyInPrompt = $global:HayattyInReadLine = $global:HayattyMarked = $false
$global:HayattyPromptText = $global:HayattyReadLineText = $global:HayattyErrorText = ''
$global:HayattyBuiltinPrompt = '*fwlink/?LinkID=225750*'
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
function global:Write-HayattyPromptMark([bool]$ok) {
    $code = 0
    if (!$ok) {
        # A cmdlet can fail before any program has set the exit code. Strict mode rejects the variable.
        $last = $ExecutionContext.SessionState.PSVariable.Get('LASTEXITCODE')
        $code = if ($last -and $last.Value) { $last.Value } else { 1 }
    }
    $esc = [char]27
    $bel = [char]7
    # Path can start with the name of a provider or of a drive that only PowerShell knows.
    $folder = $ExecutionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
    # Keep the OSC payload ASCII across ConPTY, including for non-ASCII folder names.
    $cwd = ';cwd-uri=' + [Uri]::EscapeDataString($folder)
    # The terminal ignores a mark of more than 4096 bytes. Record the command without its folder.
    if ($cwd.Length -gt 4000) { $cwd = '' }
    [Console]::Write("$esc]133;D;$code$bel$esc]133;A$cwd$bel")
    $global:HayattyMarked = $true
}
# A later prompt can call this wrapper as the previous one. Each wrapper keeps the function that it
# replaced in a closure, and only the outermost writes the marks.
function global:Add-HayattyPrompt {
    $inner = $function:prompt
    $builtin = "$inner" -like $global:HayattyBuiltinPrompt
    $function:global:prompt = {
        $ok = $?
        if (!$global:HayattyInPrompt) {
            foreach ($name in $global:HayattyImageVariables) {
                if ([Environment]::GetEnvironmentVariable($name) -eq '1') {
                    Remove-Item -LiteralPath "Env:$name"
                }
            }
            $global:HayattyImageVariables = @()
            # Importing PSReadLine again defines the function again.
            $reader = "$function:PSConsoleHostReadLine"
            if ($reader -and $reader -cne $global:HayattyReadLineText) { Add-HayattyReadLine }
            Write-HayattyPromptMark $ok
        }
        $outermost = !$global:HayattyInPrompt
        $global:HayattyInPrompt = $true
        try {
            # The lines above set $? to true. Restore a failure without output or an entry in $Error.
            if (!$ok) { Microsoft.PowerShell.Utility\Write-Error 'Previous command failed' -ErrorAction Ignore }
            $values = @(& $inner)
        } finally {
            $global:HayattyInPrompt = !$outermost
        }
        if (!$outermost) { return $values }
        # PowerShell shows the first value, and marks only its own prompt in the debugger.
        $p = if ($values.Count) { $values[0] } else { '' }
        if ($builtin -and $ExecutionContext.SessionState.PSVariable.Get('PSDebugContext')) { $p = "[DBG]: $p" }
        "$p$([char]27)]133;B$([char]7)"
    }.GetNewClosure()
    $global:HayattyPromptText = "$function:prompt"
    $global:HayattyNewPrompt = $inner
}
# PSReadLine shows the end of the prompt in red for a syntax error. It finds the text by itself only for
# a prompt without commands and method calls, which a wrapper is not. The options are read directly,
# because the first use of a cmdlet of PSReadLine takes tens of milliseconds.
function global:Set-HayattyErrorText([scriptblock]$prompt) {
    $options = [Microsoft.PowerShell.PSConsoleReadLine]::GetOptions()
    # Older versions have no such option, and the profile can have chosen the text.
    if (!$options.PSObject.Properties['PromptText'] -or "$($options.PromptText)" -cne $global:HayattyErrorText) { return }
    $text = ''
    if ("$prompt" -like $global:HayattyBuiltinPrompt) {
        $text = '> '
    } elseif (!$prompt.Ast.Find({
            $args[0] -is [System.Management.Automation.Language.CommandAst] -or
            $args[0] -is [System.Management.Automation.Language.InvokeMemberExpressionAst] }, $true)) {
        $values = @(& $prompt)
        if ($values.Count -and "$($values[0])" -match '\S\s*$') { $text = $Matches[0] }
    }
    $options.PromptText = $global:HayattyErrorText = $text
}
function global:Add-HayattyReadLine {
    $inner = $function:PSConsoleHostReadLine
    $function:global:PSConsoleHostReadLine = {
        $ok = $?
        $outermost = !$global:HayattyInReadLine
        if ($outermost) {
            # A profile that is loaded again or a virtual environment defines the function again.
            $shown = "$function:prompt"
            if ($shown -and $shown -cne $global:HayattyPromptText) {
                Add-HayattyPrompt
                # The new prompt is already on the screen. Mark at least where the next command starts.
                if (!$global:HayattyMarked) {
                    Write-HayattyPromptMark $ok
                    [Console]::Write("$([char]27)]133;B$([char]7)")
                }
            }
            # The prompt is on the screen by now. This can take a moment for a new one.
            if ($global:HayattyNewPrompt -and (Get-Module PSReadLine)) { Set-HayattyErrorText $global:HayattyNewPrompt }
            $global:HayattyNewPrompt = $null
        }
        $global:HayattyInReadLine = $true
        $global:HayattyMarked = $false
        try {
            if (!$ok) { Microsoft.PowerShell.Utility\Write-Error 'Previous command failed' -ErrorAction Ignore }
            $line = & $inner
        } finally {
            $global:HayattyInReadLine = !$outermost
        }
        if ($outermost -and ![string]::IsNullOrWhiteSpace($line)) {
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
    }.GetNewClosure()
    $global:HayattyReadLineText = "$function:PSConsoleHostReadLine"
}
Add-HayattyPrompt
if ("$function:PSConsoleHostReadLine") { Add-HayattyReadLine }

# PSReadLine owns the prediction and the edit buffer. Older versions (including
# Windows PowerShell's inbox module) keep their original key bindings.
if ($global:HayattyReadLineText -and (Get-Module PSReadLine) -and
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

    # Predictions are on by default since 2.2.6. From then on, "None" is a choice of the user.
    $options = [Microsoft.PowerShell.PSConsoleReadLine]::GetOptions()
    if (@(Get-Module PSReadLine)[0].Version -lt '2.2.6' -and $options.PredictionSource -eq 'None') {
        Set-PSReadLineOption -PredictionSource History -ErrorAction SilentlyContinue
    }
    if ($options.PSObject.Properties['PredictionViewStyle'] -and $options.PredictionViewStyle -ne 'InlineView') {
        Set-PSReadLineOption -PredictionViewStyle InlineView -ErrorAction SilentlyContinue
    }
    # Without a prediction, a key does what it did before. The script block of a user cannot be called
    # from here, so its key stays as it is.
    $global:HayattyKeys = @{}
    foreach ($chord in 'Tab', 'RightArrow') {
        $handlers = @(Get-PSReadLineKeyHandler -Chord $chord)
        $name = if ($handlers.Count) { "$($handlers[0].Function)" } else { '' }
        if (!$name -or ("$($handlers[0].Group)" -ne 'Custom' -and [Microsoft.PowerShell.PSConsoleReadLine].GetMethod($name))) {
            $global:HayattyKeys[$chord] = $name
        }
    }
    if ($global:HayattyKeys.Count) {
        Set-PSReadLineKeyHandler -Chord ([string[]]$global:HayattyKeys.Keys) -ScriptBlock {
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
            $name = $global:HayattyKeys["$($key.Key)"]
            if ($name) { $editor::$name($key, $arg) }
        }
    }
}
