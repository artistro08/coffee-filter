using System.Diagnostics;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.Windows.AppLifecycle;

namespace CoffeeFilter;

/// <summary>
/// Single instance entry point. A second launch (or a coffee-filter:// link) hands off
/// to the running app, which shows its window, so only one core ever runs.
/// </summary>
public static class Program
{
    [STAThread]
    private static int Main(string[] launch)
    {
        // Chrome Extension Helper: Chrome starts the app through its execution alias with the
        // extension's origin. The core does the work on the same stdin/stdout; the Store refuses a
        // second, hidden app entry that would start the core directly.
        if (launch.Length > 0 && launch[0].StartsWith("chrome-extension://", StringComparison.Ordinal))
        {
            // .NET hands its own stdin/stdout to the child only when some stream is redirected, so
            // stderr is (and thrown away); otherwise the core gets a console of its own and hears nothing
            var helper = new ProcessStartInfo(Path.Combine(AppContext.BaseDirectory, "coffee-filter-core.exe"))
            {
                UseShellExecute       = false,
                CreateNoWindow        = true,
                RedirectStandardError = true,
            };
            foreach (var arg in launch) { helper.ArgumentList.Add(arg); }
            using var core = Process.Start(helper)!;
            core.ErrorDataReceived += (_, _) => { };
            core.BeginErrorReadLine();
            core.WaitForExit();
            return core.ExitCode;
        }

        WinRT.ComWrappersSupport.InitializeComWrappers();

        var instance = AppInstance.FindOrRegisterForKey("CoffeeFilter");
        if (!instance.IsCurrent)
        {
            // This launch is the one Windows lets come to the front; pass that on, so the window
            // (and an install dialog) opens on top instead of behind the browser
            Native.AllowSetForegroundWindow(instance.ProcessId);
            var args = AppInstance.GetCurrent().GetActivatedEventArgs();
            Task.Run(() => instance.RedirectActivationToAsync(args).AsTask()).Wait();
            return 0;
        }
        instance.Activated += (_, e) => App.ActivateFromAnyThread(e);

        Application.Start(p =>
        {
            SynchronizationContext.SetSynchronizationContext(new DispatcherQueueSynchronizationContext(DispatcherQueue.GetForCurrentThread()));
            _ = new App();
        });
        return 0;
    }
}
