$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$window = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]::new([long]$env:HAYATTY_TEST_HWND))
$terminal = [System.Windows.Automation.TreeWalker]::RawViewWalker.GetFirstChild($window)
if ($null -eq $terminal -or $terminal.Current.Name -cne 'First') {
    throw "Missing terminal or wrong tab name: $($terminal.Current.Name)"
}
$pattern = $terminal.GetCurrentPattern([System.Windows.Automation.TextPattern]::Pattern)
$lines = $pattern.GetVisibleRanges()
$line = $pattern.DocumentRange
$unit = [System.Windows.Automation.Text.TextUnit]::Line
$line.ExpandToEnclosingUnit($unit)
if ($lines.Length -ne 1 -or $line.GetText(-1).TrimEnd() -cne 'visible 日本') {
    throw "Wrong first line: $($line.GetText(-1))"
}
if ($line.Move($unit, 1) -ne 1 -or $line.GetText(-1).TrimEnd() -cne 'line two') {
    throw "Wrong second line: $($line.GetText(-1))"
}
if ($line.GetBoundingRectangles().Length -ne 1) { throw 'Missing line bounds' }
# UIA delivers events on a worker thread that has no PowerShell runspace.
# Subscribe only to this synthetic terminal, before telling the host to switch.
$references = @(
    [System.Windows.Automation.Automation].Assembly.Location
    [System.Windows.Automation.AutomationProperty].Assembly.Location
    [System.Windows.Rect].Assembly.Location
)
Add-Type -ReferencedAssemblies $references -TypeDefinition @'
using System;
using System.Threading.Tasks;
using System.Windows.Automation;

public static class TabNameEvent
{
    public static bool SwitchAndWait(AutomationElement terminal)
    {
        var received = new TaskCompletionSource<bool>();
        AutomationPropertyChangedEventHandler handler = (sender, change) => {
            if (change.Property == AutomationElement.NameProperty && (change.NewValue as string) == "Second")
                received.TrySetResult(true);
        };
        Automation.AddAutomationPropertyChangedEventHandler(
            terminal, TreeScope.Element, handler, AutomationElement.NameProperty);
        try {
            Console.WriteLine("switch");
            Console.ReadLine();
            return received.Task.Wait(TimeSpan.FromSeconds(10));
        } finally {
            Automation.RemoveAutomationPropertyChangedEventHandler(terminal, handler);
        }
    }
}
'@
if (-not [TabNameEvent]::SwitchAndWait($terminal)) {
    throw 'Missing NameProperty change event for the second tab'
}
if ($terminal.Current.Name -cne 'Second' -or $pattern.DocumentRange.GetText(8) -cne 'switched') {
    throw 'The provider retained the previous tab'
}
