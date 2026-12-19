-- Run with the installed Hayatty.app and zsh. The test workspace stays open for inspection.
tell application id "dev.owayo.hayatty"
    set originalID to current workspace ID
    if class of originalID is not integer then error "current workspace ID did not return an integer"
    set newID to create workspace working folder "/tmp"
    if class of newID is not integer then error "create workspace did not return an integer"
    set initialTab to current tab ID workspace ID newID
    set newTab to create tab workspace ID newID working folder "/tmp"
    if (list workspaces) does not contain newID then error "Workspace is missing"
    if (list tabs workspace ID newID) does not contain newTab then error "Tab is missing"
    select workspace originalID
    if (current workspace ID) is not originalID then error "Workspace switch failed"
    select tab initialTab workspace ID newID
    if (current workspace ID) is not newID then error "Tab is in the wrong workspace"
    if (current tab ID) is not initialTab then error "Tab switch failed"
    set folderPath to tab directory workspace ID newID tab ID newTab
    if folderPath is not in {"/tmp", "/private/tmp"} then error "Wrong directory"
    try
        select tab -1 workspace ID newID
        error "Invalid tab ID was accepted"
    on error messageText number errorNumber
        if errorNumber is not -1708 then error messageText number errorNumber
    end try
    set targetTab to do script "printf 'hayatty-%s\\n' ok" workspace ID newID tab ID newTab
    if targetTab is not newTab then error "do script returned the wrong tab ID"
    repeat 150 times
        delay 0.1
        set outputText to read output workspace ID newID tab ID newTab
        if outputText contains "hayatty-ok" then
            select tab newTab workspace ID newID
            return outputText
        end if
    end repeat
    error "No output from zsh within 15 seconds"
end tell
