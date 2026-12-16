using System.Text.Json;
using System.Text.Json.Nodes;
using CoffeeFilter;

namespace CoffeeFilter.Tests;

/// <summary>
/// Drives the real coffee-filter-core.exe through CoreClient, the same way the app does,
/// in an isolated temp profile. Never starts the proxy, so no system settings change.
/// </summary>
[Collection("Core")]
public sealed class CoreClientTests : IDisposable
{
    private readonly string _profile = Path.Combine(Path.GetTempPath(), $"coffee-filter-tests-{Guid.NewGuid():N}");
    private readonly string? _originalLocalAppData = Environment.GetEnvironmentVariable("LOCALAPPDATA");
    private readonly CoreClient _core;

    public CoreClientTests()
    {
        // Profile with one cached test list (named like the core names it: name plus a hash of
        // its URL) and an empty scriptlet library, so nothing is downloaded and no CA exists
        const string listUrl = "https://invalid.invalid/test.txt";
        var dir  = Path.Combine(_profile, "CoffeeFilter");
        var hash = Convert.ToHexStringLower(System.Security.Cryptography.SHA1.HashData(System.Text.Encoding.UTF8.GetBytes(listUrl)))[..8];
        Directory.CreateDirectory(Path.Combine(dir, "lists"));
        File.WriteAllText(Path.Combine(dir, "lists", $"Test-{hash}.txt"), "||ads.example.com^\n||track.example.com^\n");
        File.WriteAllText(Path.Combine(dir, "scriptlets.json"), """{"version":"0","scriptlets":[]}""");
        File.WriteAllText(Path.Combine(dir, "config.json"), JsonSerializer.Serialize(new
        {
            port       = 18230,
            exclusions = Array.Empty<string>(),
            lists      = new[] { new { name = "Test", url = listUrl, enabled = true, kind = "ads" } },
        }));

        // The child process inherits this, so it reads and writes only the temp profile
        Environment.SetEnvironmentVariable("LOCALAPPDATA", _profile);
        _core = new CoreClient();
    }

    public void Dispose()
    {
        _core.Dispose();
        Environment.SetEnvironmentVariable("LOCALAPPDATA", _originalLocalAppData);
        Directory.Delete(_profile, recursive: true);
    }

    [Fact]
    public async Task ReadyReplyMapsSnakeCaseStatus()
    {
        var reply = await _core.WaitReadyAsync();

        Assert.True(reply.Ok);
        Assert.NotNull(reply.Status);
        Assert.False(reply.Status.Running);
        Assert.False(reply.Status.CertInstalled);
        Assert.Equal(2, reply.Status.Rules);
        Assert.Equal(18230, reply.Status.Port);
        Assert.Equal("ads", Assert.Single(reply.Status.Lists).Kind);
    }

    [Fact]
    public async Task TogglingAListRebuildsRules()
    {
        await _core.WaitReadyAsync();

        var off = await _core.SendAsync("set_list", new JsonObject { ["name"] = "Test", ["enabled"] = false });
        Assert.True(off.Ok);
        Assert.Equal(0, off.Status!.Rules);
        Assert.False(off.Status.Lists[0].Enabled);

        var on = await _core.SendAsync("set_list", new JsonObject { ["name"] = "Test", ["enabled"] = true });
        Assert.Equal(2, on.Status!.Rules);
    }

    [Fact]
    public async Task AddAndRemoveCustomList()
    {
        await _core.WaitReadyAsync();

        var bad = await _core.SendAsync("add_list", new JsonObject { ["name"] = "Bad", ["url"] = "C:\\Windows\\win.ini" });
        Assert.False(bad.Ok);
        Assert.Contains("https://", bad.Error);

        // The address doesn't exist, so the list is added and its failed download is reported
        var added = await _core.SendAsync("add_list", new JsonObject { ["name"] = "Mine", ["url"] = "https://invalid.invalid/mine.txt" });
        Assert.Contains("Mine", added.Error);
        Assert.Contains(added.Status!.Lists, l => l.Name == "Mine" && l.Kind == "custom");

        var duplicate = await _core.SendAsync("add_list", new JsonObject { ["name"] = "Mine", ["url"] = "https://invalid.invalid/other.txt" });
        Assert.False(duplicate.Ok);

        var removed = await _core.SendAsync("remove_list", new JsonObject { ["name"] = "Mine" });
        Assert.DoesNotContain(removed.Status!.Lists, l => l.Name == "Mine");
    }

    [Fact]
    public async Task DamagedSettingsAreKeptAsideAndDefaultsUsed()
    {
        await _core.WaitReadyAsync();
        _core.Dispose();

        var dir = Path.Combine(_profile, "CoffeeFilter");
        File.WriteAllText(Path.Combine(dir, "config.json"), "{ not settings");
        using var core = new CoreClient();
        var ready = await core.WaitReadyAsync();

        // Started anyway, said so, and kept the damaged file for the user
        Assert.False(ready.Ok);
        Assert.Contains("damaged", ready.Error);
        Assert.True(File.Exists(Path.Combine(dir, "config.json.bad")));
        Assert.NotEmpty(ready.Status!.Lists);
    }

    [Fact]
    public async Task DetailedLogTurnsOnAndOffAndIsSaved()
    {
        var ready = await _core.WaitReadyAsync();
        Assert.False(ready.Status!.DetailedLog);

        var on = await _core.SendAsync("set_detailed_log", new JsonObject { ["enabled"] = true });
        Assert.True(on.Ok);
        Assert.True(on.Status!.DetailedLog);
        var saved = File.ReadAllText(Path.Combine(_profile, "CoffeeFilter", "config.json"));
        Assert.Contains("\"detailed_log\":true", saved.Replace(" ", ""));

        var off = await _core.SendAsync("set_detailed_log", new JsonObject { ["enabled"] = false });
        Assert.False(off.Status!.DetailedLog);
    }

    [Fact]
    public async Task FilterLocalhostIsOffByDefaultTurnsOnAndIsSaved()
    {
        var ready = await _core.WaitReadyAsync();
        Assert.False(ready.Status!.FilterLocalhost);

        var on = await _core.SendAsync("set_filter_localhost", new JsonObject { ["enabled"] = true });
        Assert.True(on.Ok, on.Error);
        Assert.True(on.Status!.FilterLocalhost);
        var saved = File.ReadAllText(Path.Combine(_profile, "CoffeeFilter", "config.json"));
        Assert.Contains("\"filter_localhost\":true", saved.Replace(" ", ""));

        var off = await _core.SendAsync("set_filter_localhost", new JsonObject { ["enabled"] = false });
        Assert.False(off.Status!.FilterLocalhost);
    }

    [Fact]
    public async Task ExclusionsAreCleanedAndSaved()
    {
        await _core.WaitReadyAsync();

        var reply = await _core.SendAsync("set_exclusions", new JsonObject { ["hosts"] = new JsonArray(" MyBank.com ", "*.work.example", "bad host!", "mybank.com") });

        Assert.Equal(["mybank.com", "work.example"], reply.Status!.Exclusions);
        Assert.False(reply.Ok);
        Assert.Contains("bad host!", reply.Error);
        var saved = File.ReadAllText(Path.Combine(_profile, "CoffeeFilter", "config.json"));
        Assert.Contains("work.example", saved);
    }

    [Fact]
    public async Task UserscriptsNeedHttpsAndExist()
    {
        var ready = await _core.WaitReadyAsync();
        Assert.Empty(ready.Status!.Userscripts);

        var plain = await _core.SendAsync("add_userscript", new JsonObject { ["url"] = "http://example.com/a.user.js" });
        Assert.False(plain.Ok);
        Assert.Contains("https://", plain.Error);

        var unknown = await _core.SendAsync("set_userscript", new JsonObject { ["name"] = "Nope", ["enabled"] = false });
        Assert.False(unknown.Ok);
        Assert.Empty(unknown.Status!.Userscripts);
    }

    [Fact]
    public async Task AddExclusionAppendsToTheSavedList()
    {
        await _core.WaitReadyAsync();
        await _core.SendAsync("set_exclusions", new JsonObject { ["hosts"] = new JsonArray("bank.com") });

        var added = await _core.SendAsync("add_exclusion", new JsonObject { ["host"] = " Ads.Example.com " });
        Assert.True(added.Ok, added.Error);
        Assert.Equal(["ads.example.com", "bank.com"], added.Status!.Exclusions);

        var junk = await _core.SendAsync("add_exclusion", new JsonObject { ["host"] = "not a site!" });
        Assert.False(junk.Ok);
        Assert.Equal(2, junk.Status!.Exclusions.Count);
    }

    [Fact]
    public async Task ExcludedAppsAddAndRemove()
    {
        await _core.WaitReadyAsync();

        // Sent exactly as the app sends them: both fields, the unused one null
        var program = await _core.SendAsync("add_excluded_app", new JsonObject { ["name"] = "Tool", ["path"] = @"C:\Tools\tool.exe", ["package"] = null });
        Assert.True(program.Ok, program.Error);
        var store = await _core.SendAsync("add_excluded_app", new JsonObject { ["name"] = "Store", ["path"] = null, ["package"] = "Microsoft.WindowsStore_8wekyb3d8bbwe" });
        Assert.True(store.Ok, store.Error);
        Assert.Equal(["Store", "Tool"], store.Status!.ExcludedApps.Select(a => a.Name));
        Assert.Equal(["Microsoft.WindowsStore_8wekyb3d8bbwe", @"C:\Tools\tool.exe"], store.Status.ExcludedApps.Select(a => a.Id));

        var bad = await _core.SendAsync("add_excluded_app", new JsonObject { ["name"] = "Notes", ["path"] = @"C:\notes.txt" });
        Assert.False(bad.Ok);

        var removed = await _core.SendAsync("remove_excluded_app", new JsonObject { ["id"] = "microsoft.windowsstore_8wekyb3d8bbwe" });
        Assert.Equal(["Tool"], removed.Status!.ExcludedApps.Select(a => a.Name));
    }

    [Fact]
    public async Task NonAsciiNamesSurviveTheRoundTrip()
    {
        await _core.WaitReadyAsync();
        const string name = "Café – Liste";

        // The address doesn't exist, so the list is added and its failed download is reported (by name)
        var added = await _core.SendAsync("add_list", new JsonObject { ["name"] = name, ["url"] = "https://invalid.invalid/cafe.txt" });
        Assert.Contains(name, added.Error);
        Assert.Contains(added.Status!.Lists, l => l.Name == name);

        var toggled = await _core.SendAsync("set_list", new JsonObject { ["name"] = name, ["enabled"] = false });
        Assert.True(toggled.Ok, toggled.Error);
    }

    [Fact]
    public async Task LogRepliesWithEntriesOnlyWhenAsked()
    {
        await _core.WaitReadyAsync();

        var log = await _core.SendAsync("log", new JsonObject { ["after"] = 0 });
        Assert.True(log.Ok);
        Assert.NotNull(log.Log);
        Assert.Empty(log.Log);

        Assert.Null((await _core.SendAsync("status")).Log);
        Assert.True((await _core.SendAsync("log_stop")).Ok);
    }

    [Fact]
    public async Task StartWithoutCertificateIsRefused()
    {
        await _core.WaitReadyAsync();

        var reply = await _core.SendAsync("start");

        Assert.False(reply.Ok);
        Assert.Equal("Install the certificate first.", reply.Error);
        Assert.False(reply.Status!.Running);
    }

    [Fact]
    public async Task ExitedFiresWhenCoreEnds()
    {
        await _core.WaitReadyAsync();
        var exited = new TaskCompletionSource();
        _core.Exited += () => exited.TrySetResult();

        _core.Dispose();

        Assert.Same(exited.Task, await Task.WhenAny(exited.Task, Task.Delay(10_000)));
    }

    [Fact]
    public async Task DisposeAsyncStopsTheCore()
    {
        await _core.WaitReadyAsync();
        var exited = new TaskCompletionSource();
        _core.Exited += () => exited.TrySetResult();

        await _core.DisposeAsync();

        Assert.Same(exited.Task, await Task.WhenAny(exited.Task, Task.Delay(10_000)));
    }

    [Fact]
    public async Task BriefStatusLeavesOutTheListsAndKeepsTheRest()
    {
        await _core.WaitReadyAsync();
        await _core.SendAsync("set_exclusions", new JsonObject { ["hosts"] = new JsonArray("bank.com") });

        // The window's 2-second check: counters and on/off state, without the big lists
        var brief = await _core.SendAsync("status", new JsonObject { ["brief"] = true });
        Assert.True(brief.Ok, brief.Error);
        Assert.Equal(2, brief.Status!.Rules);
        Assert.False(brief.Status.Running);
        Assert.False(brief.Status.CertInstalled);
        Assert.NotNull(brief.Status.Problems);
        Assert.Empty(brief.Status.Lists);
        Assert.Empty(brief.Status.Exclusions);

        // A plain status still sends everything, and the app carries it over to brief replies
        var full = await _core.SendAsync("status");
        Assert.Equal("Test", Assert.Single(full.Status!.Lists).Name);
        brief.Status.KeepListsFrom(full.Status);
        Assert.Equal("Test", Assert.Single(brief.Status.Lists).Name);
        Assert.Equal(["bank.com"], brief.Status.Exclusions);
    }

    [Fact]
    public async Task UnknownCommandKeepsCoreAlive()
    {
        await _core.WaitReadyAsync();

        Assert.False((await _core.SendAsync("format_c")).Ok);
        Assert.True((await _core.SendAsync("status")).Ok);
    }
}
