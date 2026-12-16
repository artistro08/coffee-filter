using FlaUI.Core.AutomationElements;
using FlaUI.Core.Definitions;
using FlaUI.Core.Tools;
using System.Text.Json;

namespace CoffeeFilter.UITests;

/// <summary>
/// Walks through the whole window the way a person would: every section, both sub-pages,
/// every group, and the Add app dialogs (canceled, except one test that excludes a Store app and deletes it again).
/// </summary>
[Collection("App")]
public sealed class WindowTests(AppFixture app)
{
    // =========================================================================
    // MAIN PAGE
    // =========================================================================

    [Fact]
    public void SidebarShowsEverySection()
    {
        var sections = new (string Section, string[] Shown, string Hidden)[]
        {
            ("General", ["Protection", "Ad blocking", "Certificate", "Connection problems", "Exclusions", "Excluded sites", "Excluded apps", "Filter localhost", "App", "Show tray icon", "Tray icon shows blocking", "Use tray flyout", "Show window at launch", "Start with Windows", "Detailed logs"], "Update lists"),
            ("Filters", ["Filter lists", "Update lists", "Add a filter list", "Userscripts", "Add a userscript"], "Protection"),
            ("Shortcuts", ["Work anywhere in Windows, even with this window closed.", "Open the tray flyout"], "Protection"),
            ("About", ["Built with"], "Protection"),
        };
        try
        {
            foreach (var (section, shown, hidden) in sections)
            {
                app.GoTo(section);
                foreach (var name in shown)
                {
                    Assert.NotNull(app.Find(name));
                }

                Assert.True(Retry.WhileNotNull(() => app.Window.FindFirstDescendant(c => c.ByName(hidden).And(c.ByControlType(ControlType.Text))), TimeSpan.FromSeconds(3)).Success, $"\"{hidden}\" still shows in {section}");
            }

            // Quit sits in the sidebar (not pressed: that would end the run)
            Assert.NotNull(app.Window.FindFirstDescendant(c => c.ByName("Quit").And(c.ByControlType(ControlType.ListItem))));
        }
        finally
        {
            app.GoHome();
        }
    }

    [Fact]
    public void SidebarButtonSitsInTheTitleBarAndOpensTheSidebar()
    {
        app.GoHome();

        var buttons = app.Window.FindAllDescendants(c => c.ByAutomationId("PART_PaneToggleButton")).Where(b => !b.IsOffscreen).ToList();
        Assert.Single(buttons);
        var button = buttons[0];
        var window = app.Window.BoundingRectangle;
        Assert.True(button.BoundingRectangle.Top - window.Top < 48, $"the sidebar button isn't in the title bar ({button.BoundingRectangle})");

        var size  = button.BoundingRectangle;
        var first = app.Window.FindFirstDescendant(c => c.ByName("General").And(c.ByControlType(ControlType.ListItem)))?.BoundingRectangle
            ?? throw new InvalidOperationException("No General in the sidebar.");
        var close = app.Window.FindFirstDescendant(c => c.ByAutomationId("Close").And(c.ByControlType(ControlType.Button)))?.BoundingRectangle
            ?? throw new InvalidOperationException("No Close button.");
        // (Width only with the sidebar showing icons alone; with names showing, its items are wider)
        // (Up to 2 off: the sidebar sits 1 left, which looks lined up on screen though UI Automation reports it 2 off)
        Assert.True(Math.Abs(size.Left - first.Left) <= 2, $"the sidebar button ({size}) isn't over the sidebar's items ({first})");
        Assert.True(first.Width > 100 || Math.Abs(size.Width - first.Width) <= 1, $"the sidebar button ({size}) isn't as wide as the sidebar's items ({first})");
        Assert.True(Math.Abs(size.Width - size.Height) <= 1, $"the sidebar button isn't square ({size})");
        Assert.True(close.Height > size.Height && close.Height - size.Height <= 8, $"the window buttons ({close}) aren't the title bar's height around the sidebar button ({size})");

        bool NamesShown() => app.Window.FindFirstDescendant(c => c.ByName("General").And(c.ByControlType(ControlType.ListItem))) is { } item
            && item.BoundingRectangle.Width > 100;
        var before = NamesShown();
        try
        {
            button.Patterns.Invoke.Pattern.Invoke();
            Assert.True(Retry.WhileFalse(() => NamesShown() != before, TimeSpan.FromSeconds(3)).Success, "the sidebar didn't open or close");
        }
        finally
        {
            if (NamesShown() != before)
            {
                button.Patterns.Invoke.Pattern.Invoke();
            }
        }
        Assert.True(Retry.WhileFalse(() => NamesShown() == before, TimeSpan.FromSeconds(3)).Success, "the sidebar wasn't put back");
    }

    [Fact]
    public void FilterLocalhostIsSavedAndChangesTheProxySettings()
    {
        app.GoHome();
        var toggle = Retry.WhileNull(() => app.Window.FindAllDescendants(c => c.ByName("Filter localhost")).FirstOrDefault(e => e.Patterns.Toggle.IsSupported), TimeSpan.FromSeconds(5)).Result
            ?? throw new InvalidOperationException("No Filter localhost switch.");
        var config = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "CoffeeFilter", "config.json");
        bool Saved()
        {
            using var json = JsonDocument.Parse(File.ReadAllText(config));
            return json.RootElement.TryGetProperty("filter_localhost", out var on) && on.GetBoolean();
        }
        // While blocking is on, Windows is pointed at a PAC script that sends this PC's sites to the proxy
        static string? Pac()
        {
            using var key = Microsoft.Win32.Registry.CurrentUser.OpenSubKey(@"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
            return key?.GetValue("AutoConfigURL") as string;
        }
        static bool PacFiltersThisPc(string url)
        {
            using var http = new HttpClient(new HttpClientHandler { UseProxy = false });
            return http.GetStringAsync(url).GetAwaiter().GetResult().Contains("return web ? \"PROXY");
        }
        var before = toggle.Patterns.Toggle.Pattern.ToggleState.Value == ToggleState.On;
        Assert.Equal(before, Saved());
        var pacBefore = Pac();
        try
        {
            toggle.Patterns.Toggle.Pattern.Toggle();
            Assert.True(Retry.WhileFalse(() => Saved() != before, TimeSpan.FromSeconds(3)).Success, "the switch wasn't saved");
            if (pacBefore?.StartsWith("http://127.0.0.1:") == true)
            {
                Assert.True(Retry.WhileFalse(() => Pac() is { } now && now != pacBefore, TimeSpan.FromSeconds(3)).Success, "Windows wasn't pointed at a new PAC script");
                Assert.Equal(!before, PacFiltersThisPc(Pac()!));
            }
        }
        finally
        {
            // Back the way it was
            if ((toggle.Patterns.Toggle.Pattern.ToggleState.Value == ToggleState.On) != before)
            {
                toggle.Patterns.Toggle.Pattern.Toggle();
            }
        }
        Assert.True(Retry.WhileFalse(() => Saved() == before, TimeSpan.FromSeconds(3)).Success, "the switch wasn't put back");
    }

    [Fact]
    public void ShowWindowAtLaunchIsSaved()
    {
        app.GoHome();
        var toggle = Retry.WhileNull(() => app.Window.FindAllDescendants(c => c.ByName("Show window at launch")).FirstOrDefault(e => e.Patterns.Toggle.IsSupported), TimeSpan.FromSeconds(5)).Result
            ?? throw new InvalidOperationException("No Show window at launch switch.");
        bool Saved()
        {
            using var json = AppFixture.ReadAppSettings();
            return json.RootElement.TryGetProperty("ShowWindowAtLaunch", out var on) && on.GetBoolean();
        }
        var before = toggle.Patterns.Toggle.Pattern.ToggleState.Value == ToggleState.On;
        Assert.Equal(before, Saved());
        try
        {
            toggle.Patterns.Toggle.Pattern.Toggle();
            Assert.True(Retry.WhileFalse(() => Saved() != before, TimeSpan.FromSeconds(3)).Success, "the switch wasn't saved");
        }
        finally
        {
            // Back the way it was
            if ((toggle.Patterns.Toggle.Pattern.ToggleState.Value == ToggleState.On) != before)
            {
                toggle.Patterns.Toggle.Pattern.Toggle();
            }
        }
        Assert.True(Retry.WhileFalse(() => Saved() == before, TimeSpan.FromSeconds(3)).Success, "the switch wasn't put back");
    }

    [Fact]
    public void TrayIconShowsBlockingIsSavedAndLocksTheStyle()
    {
        app.GoHome();
        var toggle = TrayBlockingSwitch();
        var box    = TrayStyleBox();
        // Missing from app.json means the default, on
        static bool Saved()
        {
            using var json = AppFixture.ReadAppSettings();
            return !json.RootElement.TryGetProperty("TrayIconShowsBlocking", out var on) || on.GetBoolean();
        }
        bool IsOn() => toggle.Patterns.Toggle.Pattern.ToggleState.Value == ToggleState.On;
        var before = IsOn();
        Assert.Equal(before, Saved());
        Assert.Equal(!before, box.IsEnabled);
        try
        {
            toggle.Patterns.Toggle.Pattern.Toggle();
            Assert.True(Retry.WhileFalse(() => Saved() != before, TimeSpan.FromSeconds(3)).Success, "the switch wasn't saved");
            Assert.True(Retry.WhileFalse(() => box.IsEnabled == before, TimeSpan.FromSeconds(3)).Success, "the style box didn't follow the switch");
        }
        finally
        {
            // Back the way it was
            if (IsOn() != before)
            {
                toggle.Patterns.Toggle.Pattern.Toggle();
            }
        }
        Assert.True(Retry.WhileFalse(() => Saved() == before, TimeSpan.FromSeconds(3)).Success, "the switch wasn't put back");
    }

    [Fact]
    public void TrayIconStyleIsSaved()
    {
        app.GoHome();

        // The style only applies with Tray icon shows blocking off
        var toggle      = TrayBlockingSwitch();
        var followedOn  = toggle.Patterns.Toggle.Pattern.ToggleState.Value == ToggleState.On;
        if (followedOn)
        {
            toggle.Patterns.Toggle.Pattern.Toggle();
        }
        try
        {
            Assert.True(Retry.WhileFalse(() => TrayStyleBox().IsEnabled, TimeSpan.FromSeconds(3)).Success, "the style box stayed grayed out");
            var box = TrayStyleBox();
            bool Saved()
            {
                using var json = AppFixture.ReadAppSettings();
                return json.RootElement.TryGetProperty("SolidTrayIcon", out var on) && on.GetBoolean();
            }
            var before = Saved();
            Assert.Equal(before ? "Solid" : "Outline", box.SelectedItem?.Name);
            try
            {
                box.Select(before ? 0 : 1);
                box.Collapse();
                Assert.True(Retry.WhileFalse(() => Saved() != before, TimeSpan.FromSeconds(3)).Success, "the style wasn't saved");
            }
            finally
            {
                // Back the way it was
                box.Select(before ? 1 : 0);
                box.Collapse();
            }
            Assert.True(Retry.WhileFalse(() => Saved() == before, TimeSpan.FromSeconds(3)).Success, "the style wasn't put back");
        }
        finally
        {
            if (followedOn && toggle.Patterns.Toggle.Pattern.ToggleState.Value != ToggleState.On)
            {
                toggle.Patterns.Toggle.Pattern.Toggle();
            }
        }
    }

    private AutomationElement TrayBlockingSwitch() =>
        Retry.WhileNull(() => app.Window.FindAllDescendants(c => c.ByName("Tray icon shows blocking")).FirstOrDefault(e => e.Patterns.Toggle.IsSupported), TimeSpan.FromSeconds(5)).Result
            ?? throw new InvalidOperationException("No Tray icon shows blocking switch.");

    private ComboBox TrayStyleBox() =>
        Retry.WhileNull(() => app.Window.FindFirstDescendant(c => c.ByName("Tray icon style").And(c.ByControlType(ControlType.ComboBox))), TimeSpan.FromSeconds(5)).Result?.AsComboBox()
            ?? throw new InvalidOperationException("No Tray icon style box.");

    [Fact]
    public void CardsKeepTheirButtonOnTheSameRowAtTheSmallestWidth()
    {
        app.GoHome();

        // Asking for a tiny size leaves the window at its minimum width
        var before = app.Window.BoundingRectangle;
        app.Window.Patterns.Transform.Pattern.Resize(100, before.Height);
        Thread.Sleep(800);
        try
        {
            foreach (var (section, header, button) in new[] { ("Filters", "Update lists", "Update now"), ("Filters", "Add a filter list", "Add list"), ("General", "Certificate", "Remove") })
            {
                app.GoTo(section);
                var text    = app.Window.FindAllDescendants(c => c.ByName(header)).First(e => e.ControlType == ControlType.Text);
                var control = app.Window.FindAllDescendants(c => c.ByName(button).And(c.ByControlType(ControlType.Button))).FirstOrDefault()
                    ?? app.Window.FindAllDescendants(c => c.ByName("Install").Or(c.ByName("Renew")).And(c.ByControlType(ControlType.Button))).First();
                text.Patterns.ScrollItem.PatternOrDefault?.ScrollIntoView();
                Thread.Sleep(200);

                // Side by side: the button starts right of the text and overlaps it vertically
                var t = text.BoundingRectangle;
                var b = control.BoundingRectangle;
                Assert.True(b.Left > t.Right, $"{button} should be right of \"{header}\" (text {t}, button {b})");
                Assert.True(b.Top < t.Bottom + 24 && b.Bottom > t.Top - 24, $"{button} should be on the same row as \"{header}\" (text {t}, button {b})");
            }
        }
        finally
        {
            app.Window.Patterns.Transform.Pattern.Resize(before.Width, before.Height);
            app.GoHome();
        }
    }

    [Fact]
    public void EveryButtonAndSwitchHasASpokenName()
    {
        var unnamed = new List<string?>();
        try
        {
            foreach (var (section, group) in new[] { ("General", "Excluded apps"), ("Filters", "General"), ("Shortcuts", null), ("About", null) })
            {
                app.GoTo(section);
                if (group is not null)
                {
                    app.Expand(group);
                }
                var controls = app.Window.FindAllDescendants(c => c.ByControlType(ControlType.Button))
                    .Where(e => e.Properties.IsOffscreen.ValueOrDefault == false || e.Properties.ClassName.ValueOrDefault == "ToggleSwitch");
                unnamed.AddRange(controls.Where(e => e.Properties.Name.IsSupported && string.IsNullOrWhiteSpace(e.Properties.Name.ValueOrDefault)).Select(e => $"{section}: {e.Properties.ClassName.ValueOrDefault}"));
            }
        }
        finally
        {
            app.GoHome();
        }
        Assert.True(unnamed.Count == 0, $"controls a screen reader can't name: {string.Join(", ", unnamed)}");
        Assert.NotNull(app.FindButton("Add app"));
    }

    // =========================================================================
    // SUB-PAGES
    // =========================================================================

    [Fact]
    public void AdBlockingOpensTheLiveLogAndBackReturns()
    {
        app.GoHome();
        app.FindButton("Ad blocking").Patterns.Invoke.Pattern.Invoke();

        Assert.NotNull(app.Find("Blocked requests show up here as they happen, newest first."));
        Assert.NotNull(app.FindButton("Clear"));
        Assert.Null(app.Window.FindFirstDescendant(c => c.ByName("Protection")));

        app.GoHome();
        Assert.NotNull(app.Find("Protection"));
    }

    [Fact]
    public void ConnectionProblemsOpensItsPageAndBackReturns()
    {
        app.GoHome();
        app.FindButton("Connection problems").Patterns.Invoke.Pattern.Invoke();

        Assert.NotNull(app.Find("Apps that couldn't connect"));
        var problems = app.Window.FindFirstDescendant(c => c.ByName("No connection problems"))
            ?? app.Window.FindFirstDescendant(c => c.ByName("Exclude").And(c.ByControlType(ControlType.Button)));
        Assert.NotNull(problems);

        app.GoHome();
        Assert.NotNull(app.Find("Protection"));
    }

    // =========================================================================
    // GROUPS
    // =========================================================================

    [Fact]
    public void FilterListGroupsShowTheirLists()
    {
        app.GoHome();
        app.GoTo("Filters");
        var group = app.Expand("General");
        var lists = Retry.WhileEmpty(() => group.FindAllDescendants(c => c.ByControlType(ControlType.Button).And(c.ByClassName("ToggleSwitch"))), TimeSpan.FromSeconds(5)).Result ?? [];
        Assert.NotEmpty(lists);
    }

    [Fact]
    public void TurningAListOnOrOffKeepsItsSwitchAndUpdatesTheCount()
    {
        app.GoHome();
        app.GoTo("Filters");
        var group  = app.Expand("General");
        var toggle = Retry.WhileNull(() => group.FindFirstDescendant(c => c.ByControlType(ControlType.Button).And(c.ByClassName("ToggleSwitch"))), TimeSpan.FromSeconds(5)).Result
            ?? throw new InvalidOperationException("No list switch in General.");
        var name   = toggle.Name;
        var id     = toggle.Properties.RuntimeId.Value;
        var before = toggle.Patterns.Toggle.Pattern.ToggleState.Value;

        // The group's "x of y on" text, read from the group as it is on screen now
        string? Count() => app.Window.FindAllDescendants(c => c.ByName("General"))
            .FirstOrDefault(e => e.ControlType != ControlType.ListItem && e.Patterns.ExpandCollapse.IsSupported)?
            .FindAllDescendants(c => c.ByControlType(ControlType.Text))
            .Select(t => t.Name)
            .FirstOrDefault(n => n.Contains(" of ") && n.EndsWith(" on"));
        var counted = Count();
        Assert.NotNull(counted);

        AutomationElement? Switch() => app.Window.FindAllDescendants(c => c.ByName(name).And(c.ByClassName("ToggleSwitch"))).FirstOrDefault();
        try
        {
            toggle.Patterns.Toggle.Pattern.Toggle();
            Assert.True(Retry.WhileFalse(() => Count() != counted, TimeSpan.FromSeconds(20)).Success, "the group's count didn't change");

            // The same switch, updated in place: a rebuilt group would hand out a new one (and lose focus)
            var after = Switch() ?? throw new InvalidOperationException($"\"{name}\" is gone.");
            Assert.Equal(id, after.Properties.RuntimeId.Value);
            Assert.NotEqual(before, after.Patterns.Toggle.Pattern.ToggleState.Value);
        }
        finally
        {
            // Back the way it was
            var now = Switch();
            if (now is not null && now.Patterns.Toggle.Pattern.ToggleState.Value != before)
            {
                now.Patterns.Toggle.Pattern.Toggle();
            }
        }
        Assert.True(Retry.WhileFalse(() => Count() == counted, TimeSpan.FromSeconds(20)).Success, "the list wasn't put back");
    }

    [Fact]
    public void ExcludedSitesHasBulkAddInsideTheGroup()
    {
        app.GoHome();
        var group = app.Expand("Excluded sites");
        Assert.NotNull(group.FindFirstDescendant(c => c.ByName("Add several sites")));
        Assert.NotNull(group.FindFirstDescendant(c => c.ByName("Bulk add").And(c.ByControlType(ControlType.Button))));
        Assert.NotNull(app.FindButton("Add site"));
    }

    [Fact]
    public void ExcludedAppsShowsItsListOrEmptyState()
    {
        app.GoHome();
        var group = app.Expand("Excluded apps");
        var any   = Retry.WhileNull(
            () => group.FindFirstDescendant(c => c.ByName("No excluded apps"))
                ?? group.FindAllDescendants(c => c.ByControlType(ControlType.Button)).FirstOrDefault(b => b.Properties.Name.ValueOrDefault?.StartsWith("Delete ") == true),
            TimeSpan.FromSeconds(5)).Result;
        Assert.NotNull(any);
    }

    [Fact]
    public void AboutNamesTheAuthor()
    {
        app.GoTo("About");
        try
        {
            app.Expand("Coffee Filter");
            Assert.NotNull(app.Find("Built by Devin Green (artistro08)"));
        }
        finally
        {
            app.GoHome();
        }
    }

    // =========================================================================
    // ADD APP DIALOGS
    // =========================================================================

    [Fact]
    public void StoreAppListShowsNamedAppsWithIcons()
    {
        app.GoHome();
        app.Expand("Excluded apps");
        OpenAddAppMenu();
        Retry.WhileNull(() => FindAnywhere("Microsoft Store app…"), TimeSpan.FromSeconds(5)).Result!.Patterns.Invoke.Pattern.Invoke();

        var dialog = Retry.WhileNull(() => FindAnywhere("Exclude a Microsoft Store app"), TimeSpan.FromSeconds(10)).Result;
        Assert.NotNull(dialog);
        try
        {
            var list  = Retry.WhileNull(() => app.Window.FindFirstDescendant(c => c.ByName("Installed apps")), TimeSpan.FromSeconds(25)).Result!;
            var items = Retry.WhileTrue(() => list.FindAllChildren(c => c.ByControlType(ControlType.ListItem)).Length < 3, TimeSpan.FromSeconds(25)).Success
                ? list.FindAllChildren(c => c.ByControlType(ControlType.ListItem))
                : [];
            Assert.True(items.Length >= 3, $"expected several installed apps, got {items.Length}");
            Thread.Sleep(800);
            items = list.FindAllChildren(c => c.ByControlType(ControlType.ListItem));

            // Every visible row has a name, and the rows show icons
            foreach (var item in items.Take(8))
            {
                Assert.False(string.IsNullOrWhiteSpace(item.Properties.Name.ValueOrDefault), "a row has no name");
                var text = item.FindFirstDescendant(c => c.ByControlType(ControlType.Text));
                Assert.False(string.IsNullOrWhiteSpace(text?.Properties.Name.ValueOrDefault), $"row \"{item.Properties.Name.ValueOrDefault}\" shows no name");
            }
            Retry.WhileTrue(() => items.Take(8).Count(i => i.FindFirstDescendant(c => c.ByControlType(ControlType.Image)) is { BoundingRectangle.Width: > 0 }) == 0, TimeSpan.FromSeconds(5));
            Assert.True(items.Take(8).Any(i => i.FindFirstDescendant(c => c.ByControlType(ControlType.Image)) is { BoundingRectangle.Width: > 0 }), "no row shows an icon");

            // Only apps you can open from Start, like the Settings app picker: Windows' hidden parts stay out
            var names = list.FindAllChildren(c => c.ByControlType(ControlType.ListItem)).Select(i => i.Properties.Name.ValueOrDefault).ToList();
            Assert.DoesNotContain("App Resolver", names);
            Assert.DoesNotContain("AsyncTextService", names);

            // Choosing an app turns on Exclude (canceled below, so nothing is saved)
            items[0].Patterns.SelectionItem.Pattern.Select();
            var exclude = Retry.WhileNull(() => FindAnywhere("Exclude"), TimeSpan.FromSeconds(5)).Result;
            Assert.True(Retry.WhileFalse(() => exclude?.IsEnabled == true, TimeSpan.FromSeconds(5)).Success, "Exclude stays off after choosing an app");
            Assert.NotNull(app.Window.FindFirstDescendant(c => c.ByName("Installed apps")));

            // Scrolling builds more rows without trouble
            var scroll = list.Patterns.Scroll.PatternOrDefault;
            if (scroll is { VerticallyScrollable.Value: true })
            {
                scroll.SetScrollPercent(-1, 100);
                Thread.Sleep(600);
                scroll.SetScrollPercent(-1, 0);
                Thread.Sleep(400);
            }

            // Search narrows the list
            var first  = items[0].Properties.Name.ValueOrDefault ?? "";
            var search = app.Window.FindFirstDescendant(c => c.ByControlType(ControlType.Edit))!.AsTextBox();
            search.Text = first;
            Retry.WhileTrue(() => list.FindAllChildren(c => c.ByControlType(ControlType.ListItem)).Length >= items.Length, TimeSpan.FromSeconds(5));
            Assert.Contains(list.FindAllChildren(c => c.ByControlType(ControlType.ListItem)), i => i.Properties.Name.ValueOrDefault == first);
        }
        finally
        {
            CancelDialog();
        }
    }

    /// <summary>
    /// The one test that changes settings, and it puts them back: excludes a Store app you
    /// haven't excluded, checks it's listed, then deletes it (in finally, so even a failure
    /// undoes it). Your own excluded apps are never picked or touched.
    /// </summary>
    [Fact]
    public void ExcludingAStoreAppListsItAndDeleteRemovesIt()
    {
        app.GoHome();
        app.Expand("Excluded apps");

        // Your own excluded apps, read before the dialog covers the group; these are never picked
        var mine = app.Window.FindAllDescendants(c => c.ByControlType(ControlType.Button))
            .Select(b => b.Properties.Name.ValueOrDefault)
            .Where(n => n?.StartsWith("Delete ") == true)
            .ToHashSet();
        string? added = null;
        try
        {
            OpenAddAppMenu();
            Retry.WhileNull(() => FindAnywhere("Microsoft Store app…"), TimeSpan.FromSeconds(5)).Result!.Patterns.Invoke.Pattern.Invoke();
            var list  = Retry.WhileNull(() => app.Window.FindFirstDescendant(c => c.ByName("Installed apps")), TimeSpan.FromSeconds(25)).Result!;
            Retry.WhileTrue(() => list.FindAllChildren(c => c.ByControlType(ControlType.ListItem)).Length < 3, TimeSpan.FromSeconds(25));
            Thread.Sleep(800);

            // The first app that isn't already one of yours
            var pick = list.FindAllChildren(c => c.ByControlType(ControlType.ListItem))
                .FirstOrDefault(i => i.Properties.Name.ValueOrDefault is { Length: > 0 and <= 100 } name && !name.Contains('\n') && !mine.Contains($"Delete {name}"));
            Assert.NotNull(pick);
            var name = pick.Properties.Name.ValueOrDefault!;

            pick.Patterns.SelectionItem.Pattern.Select();
            Assert.True(Retry.WhileFalse(() => FindAnywhere("Exclude")?.IsEnabled == true, TimeSpan.FromSeconds(5)).Success, "Exclude stays off after choosing an app");
            FindAnywhere("Exclude")!.Patterns.Invoke.Pattern.Invoke();
            added = name;

            // Listed in the group
            var delete = Retry.WhileNull(() => DeleteButton(name), TimeSpan.FromSeconds(10)).Result;
            Assert.True(delete is not null, $"\"{name}\" wasn't added to Excluded apps");

            // With its real icon (the package logo), not just a symbol: an image on the new row itself
            app.Expand("Excluded apps");
            var row = Retry.WhileNull(() => DeleteButton(name)?.Parent, TimeSpan.FromSeconds(5)).Result;
            Assert.True(row is not null, $"no row for \"{name}\"");
            Assert.True(Retry.WhileFalse(() => row.FindFirstDescendant(c => c.ByControlType(ControlType.Image)) is { BoundingRectangle.Width: > 0 }, TimeSpan.FromSeconds(5)).Success, $"\"{name}\" shows no icon");

            // And Delete takes it out
            delete.Patterns.Invoke.Pattern.Invoke();
            Assert.True(Retry.WhileNotNull(() => DeleteButton(name), TimeSpan.FromSeconds(10)).Success, $"Delete didn't remove \"{name}\"");
            added = null;
        }
        finally
        {
            if (FindAnywhere("Exclude a Microsoft Store app") is not null)
            {
                CancelDialog();
            }

            // Put the settings back the way they were, whatever happened above
            if (added is not null)
            {
                app.Expand("Excluded apps");
                Retry.WhileNull(() => DeleteButton(added), TimeSpan.FromSeconds(5)).Result?.Patterns.Invoke.Pattern.Invoke();
                var removed = Retry.WhileNotNull(() => DeleteButton(added), TimeSpan.FromSeconds(10)).Success;
                Assert.True(removed, $"couldn't undo: \"{added}\" is still in Excluded apps; delete it by hand");
            }
        }
    }

    /// <summary>
    /// The Delete button of an excluded app, in the Excluded apps group.
    /// </summary>
    private AutomationElement? DeleteButton(string name) =>
        app.Window.FindFirstDescendant(c => c.ByName($"Delete {name}").And(c.ByControlType(ControlType.Button)));

    [Fact]
    public void AddSiteDialogOpensAndCancels()
    {
        app.GoHome();
        app.FindButton("Add site").Patterns.Invoke.Pattern.Invoke();
        try
        {
            Assert.NotNull(Retry.WhileNull(() => FindAnywhere("Add a site"), TimeSpan.FromSeconds(5)).Result);
        }
        finally
        {
            // Closed even when the check fails, so the next dialog test isn't blocked by it
            CancelDialog();
        }
    }

    [Fact]
    public void AddUserscriptDialogOpensAndCancels()
    {
        app.GoHome();
        app.GoTo("Filters");
        app.FindButton("Add userscript").Patterns.Invoke.Pattern.Invoke();
        try
        {
            Assert.NotNull(Retry.WhileNull(() => FindAnywhere("Web address of the .user.js file"), TimeSpan.FromSeconds(5)).Result);
        }
        finally
        {
            CancelDialog();
        }
    }

    // =========================================================================
    // HELPERS
    // =========================================================================

    /// <summary>
    /// Menus and dialogs open in popups that UI Automation lists under the desktop, not the window.
    /// </summary>
    private AutomationElement? FindAnywhere(string name) =>
        app.Window.FindFirstDescendant(c => c.ByName(name)) ?? app.Window.Automation.GetDesktop().FindFirstDescendant(c => c.ByName(name));

    private void OpenAddAppMenu()
    {
        var button = app.FindButton("Add app");
        if (button.Patterns.ExpandCollapse.IsSupported)
        {
            button.Patterns.ExpandCollapse.Pattern.Expand();
        }
        else
        {
            button.Patterns.Invoke.Pattern.Invoke();
        }
        Thread.Sleep(400);
    }

    /// <summary>
    /// Press Cancel until the dialog is gone. A press during the dialog's opening animation can
    /// be missed, and a dialog left open blocks every dialog after it.
    /// </summary>
    private void CancelDialog()
    {
        var closed = Retry.WhileTrue(() =>
        {
            var cancel = app.Window.FindFirstDescendant(c => c.ByName("Cancel").And(c.ByControlType(ControlType.Button)));
            if (cancel is null)
            {
                return false;
            }
            cancel.Patterns.Invoke.PatternOrDefault?.Invoke();
            Thread.Sleep(300);
            return true;
        }, TimeSpan.FromSeconds(5)).Success;
        Assert.True(closed, "a dialog wouldn't close");
        Thread.Sleep(300);
    }
}
