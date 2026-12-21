// This writer runs under cmd.exe in both consoles. Only the host and the
// optional Hayatty process contribute to the resource counters.
using System;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Runtime.InteropServices;
using System.Threading;

class ConsoleUsage {
    [DllImport("kernel32.dll")] static extern IntPtr GetConsoleWindow();
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
    [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int handle);
    [DllImport("kernel32.dll")] static extern bool GetConsoleMode(IntPtr handle, out uint mode);
    [DllImport("kernel32.dll")] static extern bool SetConsoleMode(IntPtr handle, uint mode);
    [DllImport("kernel32.dll")] static extern bool SetConsoleOutputCP(uint codePage);

    static Process host, app;
    static Stream output;
    static readonly string[] inputs = { "ascii", "japanese", "sgr", "gauge" };

    static int Owner(IntPtr window) {
        int pid;
        if (GetWindowThreadProcessId(window, out pid) == 0) return 0;
        return pid;
    }

    static bool Foreground() {
        // The classic console window can be owned by cmd, not conhost.
        IntPtr window = GetForegroundWindow();
        return window != IntPtr.Zero && (app == null ? window == GetConsoleWindow() : Owner(window) == app.Id);
    }

    static void CheckGrid() {
        if (Console.WindowWidth != 120 || Console.WindowHeight != 40 || Console.BufferWidth != 120)
            throw new Exception(String.Format("Expected 120x40, got {0}x{1}, buffer width {2}",
                Console.WindowWidth, Console.WindowHeight, Console.BufferWidth));
    }

    static void Write(byte[] data) {
        for (int i = 0; i < data.Length; i += 65536)
            output.Write(data, i, Math.Min(data.Length - i, 65536));
        output.Flush();
    }

    static void Sample(StreamWriter result, string name, byte[][] logs, int repeats) {
        CheckGrid();
        bool front = Foreground();
        TimeSpan h = host.TotalProcessorTime;
        TimeSpan a = app == null ? TimeSpan.Zero : app.TotalProcessorTime;
        var watch = Stopwatch.StartNew();
        long bytes = 0;
        if (logs.Length == 0) Thread.Sleep(5000);
        for (int pass = 0; pass < repeats; pass++) {
            foreach (byte[] log in logs) {
                Write(log);
                bytes += log.Length;
            }
        }
        watch.Stop();
        double hostCpu = (host.TotalProcessorTime - h).TotalSeconds;
        double appCpu = app == null ? 0 : (app.TotalProcessorTime - a).TotalSeconds;
        bool endedInFront = Foreground();
        Thread.Sleep(2000);
        CheckGrid();
        host.Refresh();
        if (app != null) app.Refresh();
        result.WriteLine("{0},{1},{2:R},{3:R},{4:R},{5},{6},{7},{8},{9},{10},{11},{12}",
            name, bytes, watch.Elapsed.TotalSeconds, hostCpu, appCpu,
            host.PrivateMemorySize64, app == null ? 0 : app.PrivateMemorySize64,
            host.WorkingSet64, app == null ? 0 : app.WorkingSet64,
            front, endedInFront, Foreground(), host.ProcessName);
        result.Flush();
    }

    static int Main(string[] args) {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
        try {
            IntPtr handle = GetStdHandle(-11);
            uint mode;
            if (!GetConsoleMode(handle, out mode) || !SetConsoleMode(handle, mode | 5) ||
                !SetConsoleOutputCP(65001)) throw new Exception("VT output unavailable");
            for (int i = 0; i < 300 && !File.Exists("owner"); i++) Thread.Sleep(50);
            string[] ids = File.ReadAllText("owner").Split(',');
            int owner = Int32.Parse(ids[0]);
            host = Process.GetProcessById(Int32.Parse(ids[1]));
            if (!host.ProcessName.Equals("conhost", StringComparison.OrdinalIgnoreCase) &&
                !host.ProcessName.Equals("OpenConsole", StringComparison.OrdinalIgnoreCase))
                throw new Exception("Unexpected console host " + host.ProcessName);
            if (owner != host.Id) {
                app = Process.GetProcessById(owner);
                if (app.ProcessName != "hayatty") throw new Exception("Unexpected terminal");
            }
            output = Console.OpenStandardOutput();
            Write(System.Text.Encoding.ASCII.GetBytes("\x1b[?25l"));
            Thread.Sleep(1000);
            int offset = Int32.Parse(args[0]);
            var logs = new byte[4][];
            using (var result = new StreamWriter("samples.csv")) {
                result.WriteLine("stage,bytes,seconds,host_cpu_s,app_cpu_s,host_private,app_private,host_ws,app_ws,front_start,front_end,front_settled,host");
                Sample(result, "idle", new byte[0][], 0);
                Sample(result, "ascii_100k", new[] { File.ReadAllBytes(@"..\inputs\ascii.warm") }, 1);
                for (int i = 0; i < inputs.Length; i++) {
                    var name = inputs[(i + offset) % inputs.Length];
                    logs[i] = File.ReadAllBytes(@"..\inputs\" + name + ".log");
                    Sample(result, name, new[] { logs[i] }, 1);
                }
                Sample(result, "mixed", logs, Int32.Parse(args[1]));
            }
            File.WriteAllText("done", "ok");
            return 0;
        } catch (Exception ex) {
            File.WriteAllText("failed", ex.Message);
            return 1;
        }
    }
}
