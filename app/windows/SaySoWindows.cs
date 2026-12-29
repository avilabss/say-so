using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Threading;

// UniFFI's names are written out, as an app may have a namespace of its own with the same name, such as App

/// <summary>What C# adds to the crate on Windows: exceptions that nobody caught.</summary>
internal static class SaySoWindows
{
    private static uniffi.say_so.SaySo? started;

    /// <summary>Call it first of all, and once. The folder is one of the app's own, for this alone.</summary>
    public static uniffi.say_so.SaySo Start(string server, string name, string version, string build, string folder)
    {
        started = uniffi.say_so.SaySo.StartOnWindows(new uniffi.say_so.App(server, name, version, build), folder);
        AppDomain.CurrentDomain.UnhandledException += (_, e) => Threw(e.ExceptionObject as Exception);
        return started;
    }

    /// <summary>
    /// For the thread that WinUI draws on. When something throws after an `await` there, WinUI ends the app without a word to
    /// its UnhandledException or to .NET.
    /// </summary>
    public static void WatchThisThread()
    {
        if (SynchronizationContext.Current is { } context) SynchronizationContext.SetSynchronizationContext(new Watched(context));
    }

    /// <summary>
    /// For what else gets to see an exception that nobody caught, such as WinUI's and WPF's UnhandledException. Only for one that
    /// ends the app: nothing that happens after it is noted.
    /// </summary>
    public static void Threw(Exception? error)
    {
        var errors = new List<uniffi.say_so.ThrownAt>();
        // Four causes and 128 places are what a report holds
        for (; error != null && errors.Count < 4; error = error.InnerException)
        {
            var places = new StackTrace(error).GetFrames().Take(128).Select(frame => (ulong)frame.GetNativeIP());
            errors.Add(new uniffi.say_so.ThrownAt(error.GetType().FullName ?? "unknown", places.ToArray()));
        }
        if (errors.Count > 0) started?.ThrewAt(errors.ToArray());
    }

    private sealed class Watched(SynchronizationContext inner) : SynchronizationContext
    {
        public override void Post(SendOrPostCallback call, object? state) => inner.Post(_ =>
        {
            try
            {
                call(state);
            }
            catch (Exception error) when (IsPassedOn(error))
            {
            }
        }, null);

        public override void Send(SendOrPostCallback call, object? state) => inner.Send(call, state);

        public override SynchronizationContext CreateCopy() => new Watched(inner.CreateCopy());

        private static bool IsPassedOn(Exception error)
        {
            Threw(error);
            return false;
        }
    }
}
