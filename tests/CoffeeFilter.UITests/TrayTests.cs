using System.Diagnostics;
using System.Runtime.InteropServices;
using FlaUI.Core.Definitions;
using FlaUI.Core.Tools;
using Microsoft.Win32;

namespace CoffeeFilter.UITests;

/// <summary>
/// The tray icon keeps its place across updates: Windows only carries it to the new install
/// folder when the icon's ID stays the same and the exe is signed by the same publisher.
/// Also checks the Show tray icon switch really hides and shows it, putting it back after.
/// </summary>
[Collection("App")]
public sealed class TrayTests(AppFixture app)
{
    private const string TrayIconId = "{2DB25E80-4F5F-404A-B185-79860FEAB53E}";

    [Fact]
    public void InstalledExeIsSignedAndTheIconUsesTheFixedId()
    {
        Assert.NotNull(app.Window);
        var folder = InstallLocation();

        // Signed by the package's publisher
#pragma warning disable SYSLIB0057 // Only reads who signed it
        var signer = System.Security.Cryptography.X509Certificates.X509Certificate.CreateFromSignedFile(Path.Combine(folder, "CoffeeFilter.exe"));
#pragma warning restore SYSLIB0057
        Assert.Equal("CN=Devin Green", signer.Subject);

        // Windows saved the running version's icon under the fixed ID
        using var settings = Registry.CurrentUser.OpenSubKey(@"Control Panel\NotifyIconSettings")!;
        var installed = Path.GetFileName(folder);
        var entry     = settings.GetSubKeyNames()
            .Select(name => settings.OpenSubKey(name))
            .FirstOrDefault(key => (key?.GetValue("ExecutablePath") as string)?.Contains(installed, StringComparison.OrdinalIgnoreCase) == true);
        Assert.NotNull(entry);
        Assert.Equal(TrayIconId, entry.GetValue("IconGuid") as string, ignoreCase: true);
    }

    [Fact]
    public void TurningTheTrayIconOffHidesItAndOnBringsItBack()
    {
        app.GoHome();
        var toggle = Retry.WhileNull(() => app.Window.FindAllDescendants(c => c.ByName("Show tray icon")).FirstOrDefault(e => e.Patterns.Toggle.IsSupported), TimeSpan.FromSeconds(5)).Result
            ?? throw new InvalidOperationException("No Show tray icon switch.");
        bool On() => toggle.Patterns.Toggle.Pattern.ToggleState.Value == ToggleState.On;
        Assert.True(On(), "Show tray icon is off; AppFixture turns it on for the run");
        Assert.True(IconShown(), "the tray icon isn't showing before the test");
        try
        {
            toggle.Patterns.Toggle.Pattern.Toggle();
            Assert.True(Retry.WhileFalse(() => !IconShown(), TimeSpan.FromSeconds(3)).Success, "the tray icon is still showing after turning it off");
        }
        finally
        {
            // Back the way it was
            if (!On())
            {
                toggle.Patterns.Toggle.Pattern.Toggle();
            }
        }
        Assert.True(Retry.WhileFalse(IconShown, TimeSpan.FromSeconds(3)).Success, "the tray icon didn't come back after turning it on");
    }

    [Fact]
    public void TheIconComesBackAfterExplorerRestarts()
    {
        Assert.NotNull(app.Window);
        Assert.True(IconShown(), "the tray icon isn't showing before the test");

        foreach (var explorer in Process.GetProcessesByName("explorer"))
        {
            explorer.Kill();
            explorer.WaitForExit(5000);
        }
        // Windows starts the shell again on its own; start it if it didn't
        if (!Retry.WhileFalse(() => FindWindowW("Shell_TrayWnd", null) != 0, TimeSpan.FromSeconds(8)).Success)
        {
            Process.Start(new ProcessStartInfo("explorer.exe") { UseShellExecute = true });
        }
        Assert.True(Retry.WhileFalse(() => FindWindowW("Shell_TrayWnd", null) != 0, TimeSpan.FromSeconds(20)).Success, "the taskbar didn't come back");
        Assert.True(Retry.WhileFalse(IconShown, TimeSpan.FromSeconds(15)).Success, "the tray icon didn't come back after Explorer restarted");
        // Icons shuffle while the taskbar fills in; judge the slot once they've settled
        Thread.Sleep(TimeSpan.FromSeconds(5));
        Assert.True(IconDrawn(), "the tray icon came back blank after Explorer restarted");
    }

    // A blank slot is only the taskbar's (slightly grainy) color; the cup is white or black on it
    private static bool IconDrawn()
    {
        var id = new NotifyIconIdentifier { Size = (uint)Marshal.SizeOf<NotifyIconIdentifier>(), Guid = Guid.Parse(TrayIconId) };
        if (Shell_NotifyIconGetRect(ref id, out var rect) != 0)
        {
            return false;
        }
        // The icon's rect is in real pixels; read the screen the same way
        var previous = SetThreadDpiAwarenessContext(-4);
        var screen   = GetDC(0);
        try
        {
            static int Brightness(uint c) => ((int)(c & 0xFF) + (int)((c >> 8) & 0xFF) + (int)((c >> 16) & 0xFF)) / 3;
            var samples = new List<int>();
            for (var x = rect.Left; x < rect.Right; x += 2)
            {
                for (var y = rect.Top; y < rect.Bottom; y += 2)
                {
                    samples.Add(Brightness(GetPixel(screen, x, y)));
                }
            }
            if (samples.Count == 0)
            {
                return false;
            }
            var background = samples.Order().ElementAt(samples.Count / 2);
            return samples.Count(b => Math.Abs(b - background) > 90) >= 5;
        }
        finally
        {
            ReleaseDC(0, screen);
            SetThreadDpiAwarenessContext(previous);
        }
    }

    [DllImport("user32.dll")]
    private static extern nint GetDC(nint hwnd);

    [DllImport("user32.dll")]
    private static extern nint SetThreadDpiAwarenessContext(nint context);

    [DllImport("user32.dll")]
    private static extern int ReleaseDC(nint hwnd, nint dc);

    [DllImport("gdi32.dll")]
    private static extern uint GetPixel(nint dc, int x, int y);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern nint FindWindowW(string className, string? windowName);

    // Asks Windows where the icon is; that fails while it's hidden or gone
    private static bool IconShown()
    {
        var id = new NotifyIconIdentifier { Size = (uint)Marshal.SizeOf<NotifyIconIdentifier>(), Guid = Guid.Parse(TrayIconId) };
        return Shell_NotifyIconGetRect(ref id, out _) == 0;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct NotifyIconIdentifier
    {
        public uint   Size;
        public IntPtr Window;
        public uint   Id;
        public Guid   Guid;
    }

    [DllImport("shell32.dll")]
    private static extern int Shell_NotifyIconGetRect(ref NotifyIconIdentifier id, out Rect rect);

    [StructLayout(LayoutKind.Sequential)]
    private struct Rect
    {
        public int Left, Top, Right, Bottom;
    }

    private static string InstallLocation()
    {
        var info = new ProcessStartInfo("powershell.exe", "-NoProfile -Command \"(Get-AppxPackage Artistro08.CoffeeFilter -Publisher 'CN=Devin Green').InstallLocation\"")
        {
            RedirectStandardOutput = true,
            UseShellExecute        = false,
            CreateNoWindow         = true,
        };
        using var process = Process.Start(info)!;
        var folder = process.StandardOutput.ReadToEnd().Trim();
        process.WaitForExit();
        return folder;
    }
}
