-- Run with the installed Hayatty.app and zsh. Test workspaces stay open for inspection.
-- Pass tab with both matching settings on, or workspace with either off.
on run argv
    if argv is not {} and argv is not {"tab"} and argv is not {"workspace"} then error "Expected tab or workspace"
    tell application id "dev.owayo.hayatty"
        set originalIDs to list workspaces
        if class of originalIDs is not list then error "Expected workspace IDs before activation"
        activate
        set activatedIDs to list workspaces
        if activatedIDs is not originalIDs then error "Workspace IDs changed or disappeared after activation"
        set originalID to current workspace ID
        if class of originalID is not integer then error "current workspace ID did not return an integer"
        if activatedIDs does not contain originalID then error "Current workspace is missing after activation"
        set newID to create workspace working folder "/tmp"
        if class of newID is not integer then error "create workspace did not return an integer"
        if activatedIDs contains newID then error "create workspace reused an existing workspace"
        set initialTab to current tab ID workspace ID newID
        set newTab to create tab workspace ID newID working folder "/tmp"
        if class of initialTab is not integer then error "Missing initial tab ID"
        if class of newTab is not integer then error "create tab did not return an integer"
        activate
        if (current workspace ID) is not newID then error "Activation changed the selected workspace"
        if (current tab ID) is not newTab then error "Activation changed the selected tab"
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
        -- /tmp is a symlink to /private/tmp. Folder matching should prefer the current workspace.
        set beforeOpen to list workspaces
        set openedID to open workspace working folder "/private/tmp"
        if class of openedID is not integer then error "open workspace did not return an integer"
        if (current workspace ID) is not openedID then error "Wrong workspace selected after opening"
        set openedTab to current tab ID workspace ID openedID
        if class of openedTab is not integer then error "Missing opened tab ID"
        if (current tab ID) is not openedTab then error "Wrong tab selected after opening"
        if openedID is newID then
            if argv is {"workspace"} then error "Expected a new workspace, got a tab"
            if (list workspaces) is not beforeOpen then error "Matching changed the workspaces"
            if (list tabs workspace ID newID) is not {initialTab, newTab, openedTab} then error "Expected one more tab"
        else
            if argv is {"tab"} then error "Expected a tab, got a new workspace"
            if beforeOpen contains openedID then error "Opened a different existing workspace"
            if (list workspaces) is not (beforeOpen & {openedID}) then error "Expected one more workspace"
            if (list tabs workspace ID openedID) is not {openedTab} then error "Expected one initial tab"
        end if
        set folderPath to tab directory workspace ID openedID tab ID openedTab
        if folderPath is not in {"/tmp", "/private/tmp"} then error "Wrong directory after opening"

        select tab initialTab workspace ID newID
        set targetTab to do script "printf 'hayatty-%s\\n' ok" workspace ID openedID tab ID openedTab
        if targetTab is not openedTab then error "do script returned the wrong tab ID"
        repeat 150 times
            delay 0.1
            set outputText to read output workspace ID openedID tab ID openedTab
            if outputText contains "hayatty-ok" then
                select tab openedTab workspace ID openedID
                return outputText
            end if
        end repeat
        error "No output from zsh within 15 seconds"
    end tell
end run
