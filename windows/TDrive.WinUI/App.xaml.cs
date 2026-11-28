using Microsoft.UI.Xaml;

namespace TDrive.WinUI;

public partial class App : Application
{
    private Window? _window;

    public App()
    {
        InitializeComponent();
    }

    protected override void OnLaunched(LaunchActivatedEventArgs args)
    {
        var cli = Environment.GetCommandLineArgs();
        for (int i = 1; i < cli.Length; i++)
        {
            if (cli[i].Equals("--setup", StringComparison.OrdinalIgnoreCase) && i + 2 < cli.Length)
            {
                _window = new SetupWindow(isUninstall: false, manifestPath: cli[i + 1], sourceOrInstallDir: cli[i + 2]);
                _window.Activate();
                return;
            }
            if (cli[i].Equals("--uninstall", StringComparison.OrdinalIgnoreCase))
            {
                var dir = i + 1 < cli.Length ? cli[i + 1] : AppContext.BaseDirectory.TrimEnd('\\', '/');
                _window = new SetupWindow(isUninstall: true, manifestPath: null, sourceOrInstallDir: dir);
                _window.Activate();
                return;
            }
        }

        _window = new MainWindow();
        _window.Activate();
    }
}
