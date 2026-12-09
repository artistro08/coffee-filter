using System.Diagnostics;
using System.Text.Json.Nodes;
using FlaUI.Core.AutomationElements;
using FlaUI.Core.Definitions;
using FlaUI.Core.Tools;
using Microsoft.Win32;

namespace CoffeeFilter.UITests;

/// <summary>
/// The Chrome extension's way in, against the installed app: Chrome's registration points at
/// the app's alias, and a change made through the helper shows in the app and is remembered.
/// Puts blocking back the way it was.
/// </summary>
[Collection("App")]
public sealed class ExtensionTests(AppFixture app)
{
    // Same as extension::ORIGIN in the core
    private const string Origin = "chrome-extension://khphkgepnpppobjgbapdeofkblnmimjg/";

    private static readonly string Alias = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), @"Microsoft\WindowsApps\coffee-filter-core.exe");

    [Fact]
    public void ChromeRegistrationPointsAtTheAlias()
    {
        Assert.NotNull(app.Window);
        using var key = Registry.CurrentUser.OpenSubKey(@"Software\Google\Chrome\NativeMessagingHosts\me.devingreen.coffee_filter");
        var file = key?.GetValue("") as string;
        Assert.True(File.Exists(file), $"Chrome's registration points at a missing file: {file}");

        var manifest = JsonNode.Parse(File.ReadAllText(file!))!;
        Assert.Equal(Alias, manifest["path"]!.GetValue<string>(), ignoreCase: true);
        Assert.Equal(Origin, manifest["allowed_origins"]![0]!.GetValue<string>());
        Assert.Single(manifest["allowed_origins"]!.AsArray());
        Assert.True(File.Exists(Alias), "the app's alias for the helper is missing");
    }

    [Fact]
    public void TheAppFollowsBlockingChangedFromTheExtension()
    {
        app.GoHome();
        var toggle = Retry.WhileNull(() => app.Window.FindAllDescendants(c => c.ByName("Turn ad blocking on or off")).FirstOrDefault(e => e.Patterns.Toggle.IsSupported), TimeSpan.FromSeconds(5)).Result
            ?? throw new InvalidOperationException("No ad blocking switch.");
        bool On() => toggle.Patterns.Toggle.Pattern.ToggleState.Value == ToggleState.On;
        var before = Ask($$"""{"cmd":"status","host":null}""");
        Assert.True(before["cert_installed"]!.GetValue<bool>(), "the certificate isn't installed, so blocking can't be turned on");
        var was = before["on"]!.GetValue<bool>();
        Assert.Equal(was, On());

        try
        {
            var reply = Ask($$"""{"cmd":"set_blocking","on":{{(!was).ToString().ToLowerInvariant()}}}""");
            Assert.True(reply["ok"]!.GetValue<bool>(), reply.ToJsonString());
            Assert.True(Retry.WhileFalse(() => On() != was, TimeSpan.FromSeconds(5)).Success, "the app's switch didn't follow the extension");
            Assert.True(Retry.WhileFalse(() => Saved() != was, TimeSpan.FromSeconds(5)).Success, "the app didn't remember the change");
        }
        finally
        {
            var back = Ask($$"""{"cmd":"set_blocking","on":{{was.ToString().ToLowerInvariant()}}}""");
            Assert.True(back["ok"]!.GetValue<bool>(), $"couldn't put blocking back: {back.ToJsonString()}");
        }
        Assert.True(Retry.WhileFalse(() => On() == was && Saved() == was, TimeSpan.FromSeconds(5)).Success, "blocking wasn't put back");
    }

    /// <summary>
    /// What the app saved for the next launch (app.json's BlockingEnabled).
    /// </summary>
    private static bool Saved()
    {
        var file = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "CoffeeFilter", "app.json");
        return JsonNode.Parse(File.ReadAllText(file))!["BlockingEnabled"]!.GetValue<bool>();
    }

    /// <summary>
    /// One request through the alias, started through cmd the way Chrome starts it.
    /// </summary>
    private static JsonNode Ask(string body)
    {
        var info = new ProcessStartInfo("cmd.exe")
        {
            RedirectStandardInput  = true,
            RedirectStandardOutput = true,
            UseShellExecute        = false,
            CreateNoWindow         = true,
        };
        foreach (var arg in new[] { "/d", "/c", Alias, Origin, "--parent-window=0" })
        {
            info.ArgumentList.Add(arg);
        }
        using var helper = Process.Start(info)!;
        var bytes = System.Text.Encoding.UTF8.GetBytes(body);
        helper.StandardInput.BaseStream.Write(BitConverter.GetBytes(bytes.Length));
        helper.StandardInput.BaseStream.Write(bytes);
        helper.StandardInput.BaseStream.Flush();

        using var output = new MemoryStream();
        helper.StandardOutput.BaseStream.CopyTo(output);
        Assert.True(helper.WaitForExit(15000), "the helper didn't finish");
        var all = output.ToArray();
        Assert.True(all.Length > 4, "the helper gave no reply");
        return JsonNode.Parse(all.AsSpan(4))!;
    }
}
