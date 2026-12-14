using Microsoft.UI.Xaml;
using System.IO;

namespace WebJku.WinUI;

public partial class App : Application
{
    private MainWindow _window;
    public App()
    {
        InitializeComponent();
        UnhandledException += (sender, args) => PreviewLog.Write("Unhandled: " + args.Exception);
    }
    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        try
        {
            _window = new MainWindow(Environment.GetCommandLineArgs().Skip(1).ToArray());
            _window.Activate();
        }
        catch (Exception ex)
        {
            PreviewLog.Write(ex.ToString());
            Exit();
        }
    }
}
internal static class PreviewLog
{
    internal static readonly string Root = Path.Combine(
        Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "webjk-winui-preview");
    internal static void Write(string message)
    {
        Directory.CreateDirectory(Root);
        File.AppendAllText(Path.Combine(Root, "preview.log"), DateTime.Now.ToString("s") + " " + message + Environment.NewLine);
    }
}
