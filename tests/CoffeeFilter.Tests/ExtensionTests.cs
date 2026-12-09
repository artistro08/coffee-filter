using System.Diagnostics;
using System.IO.Pipes;
using System.Text.Json;
using System.Text.Json.Nodes;
using CoffeeFilter;

namespace CoffeeFilter.Tests;

/// <summary>
/// The Chrome extension's path: coffee-filter-core.exe in helper mode (as Chrome starts it),
/// the private pipe, and the running core, all in a temp profile. Never starts the proxy.
/// </summary>
[Collection("Core")]
public sealed class ExtensionTests : IDisposable
{
    // Same as extension::ORIGIN in the core
    private const string Origin = "chrome-extension://khphkgepnpppobjgbapdeofkblnmimjg/";

    private readonly string _profile = Path.Combine(Path.GetTempPath(), $"coffee-filter-tests-{Guid.NewGuid():N}");
    private readonly string? _originalLocalAppData = Environment.GetEnvironmentVariable("LOCALAPPDATA");
    private readonly string _exe = Path.Combine(AppContext.BaseDirectory, "coffee-filter-core.exe");
    private readonly CoreClient _core;

    public ExtensionTests()
    {
        var dir = Path.Combine(_profile, "CoffeeFilter");
        Directory.CreateDirectory(Path.Combine(dir, "lists"));
        File.WriteAllText(Path.Combine(dir, "scriptlets.json"), """{"version":"0","scriptlets":[]}""");
        File.WriteAllText(Path.Combine(dir, "config.json"), JsonSerializer.Serialize(new { port = 18231, exclusions = Array.Empty<string>(), lists = Array.Empty<object>() }));
        Environment.SetEnvironmentVariable("LOCALAPPDATA", _profile);
        _core = new CoreClient();
    }

    public void Dispose()
    {
        _core.Dispose();
        Environment.SetEnvironmentVariable("LOCALAPPDATA", _originalLocalAppData);
        Directory.Delete(_profile, recursive: true);
    }

    /// <summary>
    /// Start the helper the way Chrome does and send one framed message.
    /// </summary>
    private async Task<(int Exit, JsonNode? Reply)> AskAsync(string body, string origin = Origin, string? profile = null)
    {
        var info = new ProcessStartInfo(_exe)
        {
            RedirectStandardInput  = true,
            RedirectStandardOutput = true,
            UseShellExecute        = false,
            CreateNoWindow         = true,
        };
        info.ArgumentList.Add(origin);
        info.ArgumentList.Add("--parent-window=0");
        if (profile is not null)
        {
            info.Environment["LOCALAPPDATA"] = profile;
        }

        using var helper = Process.Start(info)!;
        var bytes = System.Text.Encoding.UTF8.GetBytes(body);
        var input = helper.StandardInput.BaseStream;
        try
        {
            await input.WriteAsync(BitConverter.GetBytes(bytes.Length));
            await input.WriteAsync(bytes);
            await input.FlushAsync();
        }
        catch (IOException)
        {
            // A helper that refused the origin has already exited
        }

        var output = new MemoryStream();
        await helper.StandardOutput.BaseStream.CopyToAsync(output);
        await helper.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(15));
        var all = output.ToArray();
        if (all.Length < 4)
        {
            return (helper.ExitCode, null);
        }
        Assert.Equal(all.Length - 4, BitConverter.ToInt32(all, 0));
        return (helper.ExitCode, JsonNode.Parse(all.AsSpan(4)));
    }

    private string PipeName()
    {
        var dir = Path.Combine(_profile, "CoffeeFilter").ToLowerInvariant();
        var hash = Convert.ToHexStringLower(System.Security.Cryptography.SHA1.HashData(System.Text.Encoding.UTF8.GetBytes(dir)))[..16];
        return $"CoffeeFilter-{System.Security.Principal.WindowsIdentity.GetCurrent().User!.Value}-{hash}";
    }

    [Fact]
    public async Task ExcludeFromTheHelperAddsTheRootDomainAndRaisesChanged()
    {
        await _core.WaitReadyAsync();
        var changed = new TaskCompletionSource<CoreReply>();
        _core.Changed += reply => changed.TrySetResult(reply);

        var (exit, reply) = await AskAsync("""{"cmd":"exclude","host":"shop.example.com"}""");
        Assert.Equal(0, exit);
        Assert.True(reply!["ok"]!.GetValue<bool>(), reply.ToJsonString());
        Assert.True(reply["excluded"]!.GetValue<bool>());

        var status = (await changed.Task.WaitAsync(TimeSpan.FromSeconds(5))).Status!;
        Assert.Equal(["example.com"], status.Exclusions);
    }

    [Fact]
    public async Task WholeSiteAndOnlyThisSubdomainAreSeparate()
    {
        await _core.WaitReadyAsync();
        await _core.SendAsync("set_exclusions", new JsonObject { ["hosts"] = new JsonArray("example.com", "other.com") });

        // The whole site is excluded: the popup names it and the tab counts as excluded
        var (_, status) = await AskAsync("""{"cmd":"status","host":"shop.example.com"}""");
        Assert.Equal("example.com", status!["site"]!.GetValue<string>());
        Assert.True(status["site_excluded"]!.GetValue<bool>());
        Assert.False(status["host_excluded"]!.GetValue<bool>());

        // Stop excluding the whole site, then exclude only this subdomain
        var (_, stopped) = await AskAsync("""{"cmd":"include","host":"shop.example.com"}""");
        Assert.False(stopped!["excluded"]!.GetValue<bool>(), stopped.ToJsonString());
        var (_, only) = await AskAsync("""{"cmd":"exclude","host":"shop.example.com","only":true}""");
        Assert.True(only!["host_excluded"]!.GetValue<bool>(), only.ToJsonString());
        Assert.False(only["site_excluded"]!.GetValue<bool>());
        Assert.Equal(["other.com", "shop.example.com"], (await _core.SendAsync("status")).Status!.Exclusions);

        // Another subdomain is still filtered, and stopping only this one leaves the rest alone
        var (_, sibling) = await AskAsync("""{"cmd":"status","host":"www.example.com"}""");
        Assert.False(sibling!["excluded"]!.GetValue<bool>());
        await AskAsync("""{"cmd":"include","host":"shop.example.com","only":true}""");
        Assert.Equal(["other.com"], (await _core.SendAsync("status")).Status!.Exclusions);
    }

    [Fact]
    public async Task StatusAndAddressesThatArentSites()
    {
        await _core.WaitReadyAsync();
        await _core.SendAsync("set_exclusions", new JsonObject { ["hosts"] = new JsonArray("example.com") });

        var (_, covered) = await AskAsync("""{"cmd":"status","host":"www.example.com"}""");
        Assert.True(covered!["excluded"]!.GetValue<bool>());
        Assert.False(covered["on"]!.GetValue<bool>());

        var (_, address) = await AskAsync("""{"cmd":"exclude","host":"192.168.1.1"}""");
        Assert.False(address!["ok"]!.GetValue<bool>());
        var status = await _core.SendAsync("status");
        Assert.Equal(["example.com"], status.Status!.Exclusions);
    }

    [Fact]
    public async Task TurningOnWithoutACertificateSaysWhy()
    {
        await _core.WaitReadyAsync();
        var (_, reply) = await AskAsync("""{"cmd":"set_blocking","on":true}""");
        Assert.False(reply!["ok"]!.GetValue<bool>());
        Assert.Contains("certificate", reply["error"]!.GetValue<string>());
        Assert.False(reply["on"]!.GetValue<bool>());
    }

    [Fact]
    public async Task UnknownRequestsAreRefusedByTheHelper()
    {
        await _core.WaitReadyAsync();
        var (_, reply) = await AskAsync("""{"cmd":"set_exclusions","hosts":[]}""");
        Assert.False(reply!["ok"]!.GetValue<bool>());
        Assert.Equal("Unknown request.", reply["error"]!.GetValue<string>());
    }

    [Fact]
    public async Task AnotherExtensionGetsNoReply()
    {
        await _core.WaitReadyAsync();
        var (exit, reply) = await AskAsync("""{"cmd":"status","host":null}""", origin: "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/");
        Assert.NotEqual(0, exit);
        Assert.Null(reply);
    }

    [Fact]
    public async Task WithNoCoreRunningTheHelperSaysSoQuickly()
    {
        var empty = Path.Combine(_profile, "nobody");
        Directory.CreateDirectory(empty);
        var timer = Stopwatch.StartNew();
        var (_, reply) = await AskAsync("""{"cmd":"status","host":null}""", profile: empty);
        Assert.Equal("Coffee Filter isn't running.", reply!["error"]!.GetValue<string>());
        Assert.True(timer.Elapsed < TimeSpan.FromSeconds(6), $"took {timer.Elapsed}");
    }

    [Fact]
    public async Task APipeClientThatIsntTheCoreIsHungUpOn()
    {
        await _core.WaitReadyAsync();
        await using var pipe = new NamedPipeClientStream(".", PipeName(), PipeDirection.InOut);
        await pipe.ConnectAsync(5000);
        using var reader = new StreamReader(pipe);
        try
        {
            await pipe.WriteAsync("""{"cmd":"status","host":null}"""u8.ToArray().Append((byte)'\n').ToArray());
        }
        catch (IOException)
        {
            // Hung up before the write: refused, as it should be
            return;
        }
        Assert.Null(await reader.ReadLineAsync().WaitAsync(TimeSpan.FromSeconds(5)));
    }
}
