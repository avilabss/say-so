using System;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using uniffi.example_library;
using uniffi.say_so;

namespace Example;

/// <summary>Shows when to ask what.</summary>
public partial class App : Application
{
    private readonly Task<SaySo> starting = Task.Run(() => SaySoWindows.Start(
        Environment.GetCommandLineArgs().ElementAtOrDefault(1) ?? "http://127.0.0.1:8080", "example", "1.4.0", "1",
        Folder));
    private static readonly string Folder =
        Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "say-so-example");
    /// <summary>A file that is there if the app crashes at every start.</summary>
    private static readonly string CrashesAtStart = Folder + "-crashes";

    private readonly StackPanel page = new() { Spacing = 8, Padding = new Thickness(24) };
    private readonly StackPanel countQuestion = new() { Spacing = 8, Visibility = Visibility.Collapsed };
    private Window? window;

    /// <summary>Waits until it has started, so not on this thread before the first picture.</summary>
    private SaySo SaySo => starting.Result;

    public App()
    {
        InitializeComponent();
        SaySoWindows.WatchThisThread();
        UnhandledException += (_, e) => SaySoWindows.Threw(e.Exception);
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        Fill();
        window = new Window
        {
            Title = "Say So",
            Content = new ScrollViewer { Content = page },
            SystemBackdrop = new MicaBackdrop(),
        };
        window.Activated += (_, e) =>
        {
            if (e.WindowActivationState != WindowActivationState.Deactivated) Task.Run(() => SaySo.CameToFront());
        };
        window.Activate();
        // Once there is nothing else to do, which is after the first picture
        window.DispatcherQueue.TryEnqueue(DispatcherQueuePriority.Low, async () =>
        {
            // Before anything else of the app loads, in case it is that which crashes
            var asksFirst = await Task.Run(() => SaySo.ShouldAskFirst());
            if (!asksFirst && File.Exists(CrashesAtStart)) ExampleLibraryMethods.Crash("panic");
            var report = await Task.Run(() => SaySo.CrashToAskAbout());
            ShowCountQuestion();
            if (report != null) await ShowReport("The app stopped unexpectedly last time", report, isCrash: true);
        });
    }

    private void Fill()
    {
        Text(countQuestion, "May we count that you use this app?");
        Text(countQuestion, "Once a day the app would tell us that it was used, its version, your system, and roughly how often each feature was used. No name, no ID, nothing about your files. We only keep totals. You can change this in Settings.");
        Button(countQuestion, "Don't count", () => AnswerCount(false));
        Button(countQuestion, "Count", () => AnswerCount(true));
        page.Children.Add(countQuestion);

        Text(page, "The app");
        foreach (var feature in new[] { "scan", "export" })
        {
            Button(page, $"Use {feature}", () =>
            {
                SaySo.Used(feature);
                SaySo.FinishedATask();
                ShowCountQuestion();
            });
        }

        Text(page, "Settings");
        Button(page, "What is counted", () => _ = Tell("Sent once a day", SaySo.ExampleCount()));
        Button(page, "Counting on or off", () =>
        {
            var isKept = SaySo.SetCounts(SaySo.Counts() != true);
            _ = isKept ? Tell("Counting", $"{SaySo.Counts()}") : TellLost();
        });
        foreach (var choice in Enum.GetValues<Reporting>())
        {
            Button(page, $"Reports: {choice}", () => { if (!SaySo.SetReporting(choice)) _ = TellLost(); });
        }
        Button(page, "Report a problem", () => _ = AskForProblem());

        Text(page, "Crash");
        Button(page, "At every start", () => { File.WriteAllText(CrashesAtStart, ""); ExampleLibraryMethods.Crash("panic"); });
        var elsewhere = new CheckBox { Content = "On a thread of its own" };
        page.Children.Add(elsewhere);
        foreach (var how in new[] { "panic", "fault", "nowhere", "abort", "overflow", "exception" })
        {
            Button(page, how, async () =>
            {
                Action crash = how == "exception" ? () => Opens(@"C:\a\private\name.pdf") : () => ExampleLibraryMethods.Crash(how);
                if (elsewhere.IsChecked == true)
                {
                    new Thread(() => crash()).Start();
                    return;
                }
                // WinUI's automation swallows an exception from the click itself
                await Task.Yield();
                crash();
            });
        }
    }

    private static void Opens(string name)
    {
        try
        {
            throw new InvalidOperationException($"cannot open {name}");
        }
        catch (InvalidOperationException cause)
        {
            throw new NotSupportedException($"while opening {name}", cause);
        }
    }

    private void ShowCountQuestion() =>
        countQuestion.Visibility = SaySo.ShouldAskToCount() ? Visibility.Visible : Visibility.Collapsed;

    private void AnswerCount(bool yes)
    {
        if (!SaySo.SetCounts(yes)) _ = TellLost();
        ShowCountQuestion();
    }

    /// <summary>Shows all that would be sent.</summary>
    private async Task ShowReport(string title, Report report, bool isCrash, string written = "")
    {
        var note = new TextBox { PlaceholderText = "Add a sentence, if you like", Text = written };
        var always = new CheckBox { Content = "Always send reports from now on" };
        var content = new StackPanel { Spacing = 8 };
        if (isCrash)
        {
            content.Children.Add(note);
            content.Children.Add(always);
        }
        Text(content, report.Text);
        if (!await Ask(title, content, "Send", "Don't send"))
        {
            SaySo.DiscardReport(report.Id);
            return;
        }
        var submitted = SaySo.SubmitReport(report.Id, note.Text);
        if (submitted == Submitted.NotSaved)
        {
            await ShowReport("That couldn't be saved. Is the disk full?", report, isCrash, note.Text);
            return;
        }
        if (submitted == Submitted.Gone)
        {
            await Tell("Not sent", "This was already answered in another window.");
            return;
        }
        if (always.IsChecked == true && !SaySo.SetReporting(Reporting.Always)) await TellLost();
        await Tell("Thanks", $"It's on its way. To have it deleted, write to privacy@example.org and name this number:\n{report.Id}");
    }

    private async Task AskForProblem()
    {
        var note = new TextBox { PlaceholderText = "What went wrong?" };
        var content = new StackPanel { Spacing = 8, Children = { note } };
        Text(content, "We can't reply, because we don't know who you are.");
        if (await Ask("Report a problem", content, "Next", "Cancel") && SaySo.DescribeProblem(note.Text) is { } report)
        {
            await ShowReport("This would be sent", report, isCrash: false);
        }
    }

    private Task TellLost() => Tell("That couldn't be saved", "Is the disk full?");

    private async Task Tell(string title, string text) => await Ask(title, new TextBlock { Text = text, TextWrapping = TextWrapping.Wrap }, null, "OK");

    private async Task<bool> Ask(string title, UIElement content, string? yes, string no) => await new ContentDialog
    {
        XamlRoot = page.XamlRoot,
        Title = title,
        Content = new ScrollViewer { Content = content },
        PrimaryButtonText = yes ?? "",
        CloseButtonText = no,
    }.ShowAsync() == ContentDialogResult.Primary;

    private static void Text(Panel on, string text) =>
        on.Children.Add(new TextBlock { Text = text, TextWrapping = TextWrapping.Wrap });

    private static void Button(Panel on, string name, Action onClick)
    {
        var button = new Button { Content = name };
        button.Click += (_, _) => onClick();
        on.Children.Add(button);
    }
}
