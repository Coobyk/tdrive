using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text.Json;
using System.Text.Json.Serialization;
using Microsoft.UI;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Imaging;
using Microsoft.Win32;
using Windows.Graphics;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace TDrive.WinUI;

public sealed class SetupManifestDto
{
    [JsonPropertyName("app_name")]
    public string AppName { get; set; } = "TDrive (WinUI 3)";

    [JsonPropertyName("version")]
    public string Version { get; set; } = "0.3.10";

    [JsonPropertyName("install_dir_name")]
    public string InstallDirName { get; set; } = "TDrive WinUI";

    [JsonPropertyName("entry_exe")]
    public string EntryExe { get; set; } = "TDrive.WinUI.exe";

    [JsonPropertyName("shortcut_name")]
    public string ShortcutName { get; set; } = "TDrive (WinUI 3)";

    [JsonPropertyName("uninstall_key")]
    public string UninstallKey { get; set; } = "TDriveWinUI";
}

public sealed partial class SetupWindow : Window
{
    private readonly bool _isUninstall;
    private readonly string _sourceDir;
    private readonly SetupManifestDto _manifest;
    private string _installDir;
    private bool _finished;
    private bool _working;

    [DllImport("user32.dll")]
    private static extern uint GetDpiForWindow(IntPtr hwnd);

    public SetupWindow(bool isUninstall, string? manifestPath, string sourceOrInstallDir)
    {
        InitializeComponent();

        _isUninstall = isUninstall;
        _sourceDir = sourceOrInstallDir;
        _manifest = LoadManifest(manifestPath, sourceOrInstallDir);

        _installDir = isUninstall
            ? sourceOrInstallDir
            : Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Programs",
                _manifest.InstallDirName);

        ConfigureChrome();
        PopulateUi();
    }

    private static SetupManifestDto LoadManifest(string? manifestPath, string fallbackDir)
    {
        var candidate = manifestPath ?? Path.Combine(fallbackDir, "setup-manifest.json");
        try
        {
            if (File.Exists(candidate))
            {
                var parsed = JsonSerializer.Deserialize<SetupManifestDto>(File.ReadAllText(candidate));
                if (parsed is not null) return parsed;
            }
        }
        catch { }
        return new SetupManifestDto();
    }

    private void ConfigureChrome()
    {
        Title = _isUninstall ? $"Uninstall {_manifest.AppName}" : $"{_manifest.AppName} Setup";
        TitleBarCaption.Text = Title;
        SystemBackdrop = new MicaBackdrop();
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(SetupTitleBar);

        var hwnd = WindowNative.GetWindowHandle(this);
        var windowId = Win32Interop.GetWindowIdFromWindow(hwnd);
        var appWindow = AppWindow.GetFromWindowId(windowId);

        if (appWindow.Presenter is OverlappedPresenter presenter)
        {
            presenter.IsResizable = false;
            presenter.IsMaximizable = false;
        }

        var scale = Math.Max(1.0, GetDpiForWindow(hwnd) / 96.0);
        var width = (int)Math.Round(520 * scale);
        var height = (int)Math.Round(390 * scale);
        appWindow.Resize(new SizeInt32(width, height));

        var displayArea = DisplayArea.GetFromWindowId(windowId, DisplayAreaFallback.Primary);
        if (displayArea is not null)
        {
            var wa = displayArea.WorkArea;
            appWindow.Move(new PointInt32(wa.X + (wa.Width - width) / 2, wa.Y + (wa.Height - height) / 2));
        }

        var icoPath = Path.Combine(AppContext.BaseDirectory, "Assets", "tdrive.ico");
        if (File.Exists(icoPath))
        {
            appWindow.SetIcon(icoPath);
            HeaderIcon.Source = new BitmapImage(new Uri(icoPath));
        }
    }

    private void PopulateUi()
    {
        SubtitleText.Text = $"v{_manifest.Version} · Telegram-backed cloud drive";
        InstallPathText.Text = _installDir;

        if (_isUninstall)
        {
            HeadingText.Text = $"Uninstall {_manifest.AppName}";
            PathHeaderText.Text = "Installed folder";
            BrowseBtn.Visibility = Visibility.Collapsed;
            OptionsPanel.Visibility = Visibility.Collapsed;
            UninstallNoticeText.Visibility = Visibility.Visible;
            PrimaryBtn.Content = "Uninstall";
        }
        else
        {
            HeadingText.Text = $"Install {_manifest.AppName}";
            LaunchAfterCheck.Content = $"Launch {_manifest.AppName} after installation";
            PrimaryBtn.Content = "Install";
        }
    }

    private async void BrowseBtn_Click(object sender, RoutedEventArgs e)
    {
        var picker = new FolderPicker();
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        picker.FileTypeFilter.Add("*");
        var folder = await picker.PickSingleFolderAsync();
        if (folder is not null)
        {
            _installDir = Path.Combine(folder.Path, _manifest.InstallDirName);
            InstallPathText.Text = _installDir;
        }
    }

    private void SecondaryBtn_Click(object sender, RoutedEventArgs e)
    {
        if (!_working)
        {
            CleanupStagingAndExit();
        }
    }

    private async void PrimaryBtn_Click(object sender, RoutedEventArgs e)
    {
        if (_working) return;
        if (_finished)
        {
            if (!_isUninstall)
            {
                LaunchInstalledApp();
            }
            CleanupStagingAndExit();
            return;
        }

        _working = true;
        PrimaryBtn.IsEnabled = false;
        SecondaryBtn.IsEnabled = false;
        BrowseBtn.IsEnabled = false;
        OptionsPanel.Visibility = Visibility.Collapsed;
        UninstallNoticeText.Visibility = Visibility.Collapsed;
        ProgressPanel.Visibility = Visibility.Visible;

        var createDesktop = DesktopShortcutCheck.IsChecked == true;
        var launchAfter = LaunchAfterCheck.IsChecked == true;

        try
        {
            if (_isUninstall)
            {
                await RunUninstallAsync();
                HeadingText.Text = $"{_manifest.AppName} removed";
                ResultInfoBar.Title = "Uninstall complete";
                ResultInfoBar.Message = $"{_manifest.AppName} has been removed from your PC.";
                ResultInfoBar.Severity = InfoBarSeverity.Success;
                ResultInfoBar.IsOpen = true;
                ProgressPanel.Visibility = Visibility.Collapsed;
                PrimaryBtn.Content = "Close";
                PrimaryBtn.IsEnabled = true;
                SecondaryBtn.Visibility = Visibility.Collapsed;
                _finished = true;
            }
            else
            {
                await RunInstallAsync(createDesktop);
                HeadingText.Text = $"{_manifest.AppName} installed";
                ResultInfoBar.Title = "Installation complete";
                ResultInfoBar.Message = $"{_manifest.AppName} v{_manifest.Version} is ready.";
                ResultInfoBar.Severity = InfoBarSeverity.Success;
                ResultInfoBar.IsOpen = true;
                ProgressPanel.Visibility = Visibility.Collapsed;
                _finished = true;

                if (launchAfter)
                {
                    LaunchInstalledApp();
                    CleanupStagingAndExit();
                    return;
                }

                PrimaryBtn.Content = "Launch TDrive";
                PrimaryBtn.IsEnabled = true;
                SecondaryBtn.Content = "Close";
                SecondaryBtn.IsEnabled = true;
            }
        }
        catch (Exception ex)
        {
            ProgressPanel.Visibility = Visibility.Collapsed;
            ResultInfoBar.Title = _isUninstall ? "Uninstall failed" : "Installation failed";
            ResultInfoBar.Message = ex.Message;
            ResultInfoBar.Severity = InfoBarSeverity.Error;
            ResultInfoBar.IsOpen = true;
            SecondaryBtn.Content = "Close";
            SecondaryBtn.IsEnabled = true;
        }
        finally
        {
            _working = false;
        }
    }

    private void ReportProgress(double pct, string status)
    {
        DispatcherQueue.TryEnqueue(() =>
        {
            InstallProgressBar.Value = Math.Clamp(pct, 0, 100);
            ProgressStatusText.Text = status;
        });
    }

    private async Task RunInstallAsync(bool createDesktop)
    {
        await Task.Run(() =>
        {
            ReportProgress(5, "Preparing installation directory...");
            var installParent = Directory.GetParent(_installDir)?.FullName;
            if (!string.IsNullOrEmpty(installParent)) Directory.CreateDirectory(installParent);
            var stagingDir = _installDir.TrimEnd('\\', '/') + ".installing";
            var replacedDir = _installDir.TrimEnd('\\', '/') + ".replaced";
            if (Directory.Exists(stagingDir)) Directory.Delete(stagingDir, recursive: true);
            if (Directory.Exists(replacedDir)) Directory.Delete(replacedDir, recursive: true);
            Directory.CreateDirectory(stagingDir);

            var files = Directory.GetFiles(_sourceDir, "*", SearchOption.AllDirectories);
            long totalBytes = 0;
            for (int i = 0; i < files.Length; i++)
            {
                var src = files[i];
                var rel = Path.GetRelativePath(_sourceDir, src);
                var dst = Path.Combine(stagingDir, rel);
                var dstDir = Path.GetDirectoryName(dst);
                if (!string.IsNullOrEmpty(dstDir)) Directory.CreateDirectory(dstDir);
                File.Copy(src, dst, overwrite: true);
                totalBytes += new FileInfo(src).Length;

                if (i % 6 == 0 || i == files.Length - 1)
                {
                    var pct = 10.0 + 75.0 * (i + 1) / Math.Max(1, files.Length);
                    ReportProgress(pct, $"Copying {Path.GetFileName(src)} ({(i + 1) * 100 / Math.Max(1, files.Length)}%)...");
                }
            }

            ReportProgress(86, "Saving metadata...");
            File.WriteAllText(
                Path.Combine(stagingDir, "setup-manifest.json"),
                JsonSerializer.Serialize(_manifest, new JsonSerializerOptions { WriteIndented = true }));

            ReportProgress(89, "Finalizing installation atomically...");
            var hadExistingInstall = Directory.Exists(_installDir);
            if (hadExistingInstall)
            {
                Directory.Move(_installDir, replacedDir);
            }
            try
            {
                Directory.Move(stagingDir, _installDir);
            }
            catch
            {
                if (hadExistingInstall && Directory.Exists(replacedDir) && !Directory.Exists(_installDir))
                {
                    Directory.Move(replacedDir, _installDir);
                }
                throw;
            }
            if (Directory.Exists(replacedDir)) Directory.Delete(replacedDir, recursive: true);

            ReportProgress(92, "Creating Start Menu and Desktop shortcuts...");
            var entryExe = Path.Combine(_installDir, _manifest.EntryExe);
            var startMenuDir = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.Programs),
                _manifest.ShortcutName);
            Directory.CreateDirectory(startMenuDir);

            CreateShortcut(
                Path.Combine(startMenuDir, $"{_manifest.ShortcutName}.lnk"),
                entryExe,
                "",
                _installDir,
                "Telegram-backed cloud drive");

            CreateShortcut(
                Path.Combine(startMenuDir, $"Uninstall {_manifest.ShortcutName}.lnk"),
                entryExe,
                $"--uninstall \"{_installDir}\"",
                _installDir,
                $"Uninstall {_manifest.AppName}");

            if (createDesktop)
            {
                var desktopLnk = Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory),
                    $"{_manifest.ShortcutName}.lnk");
                CreateShortcut(desktopLnk, entryExe, "", _installDir, "Telegram-backed cloud drive");
            }

            ReportProgress(97, "Registering in Windows Installed Apps...");
            using var key = Registry.CurrentUser.CreateSubKey($@"Software\Microsoft\Windows\CurrentVersion\Uninstall\{_manifest.UninstallKey}");
            key?.SetValue("DisplayName", _manifest.AppName);
            key?.SetValue("DisplayVersion", _manifest.Version);
            key?.SetValue("Publisher", "Coobyk");
            key?.SetValue("InstallLocation", _installDir);
            key?.SetValue("DisplayIcon", entryExe);
            key?.SetValue("UninstallString", $"\"{entryExe}\" --uninstall \"{_installDir}\"");
            key?.SetValue("URLInfoAbout", "https://github.com/Coobyk/tdrive");
            key?.SetValue("NoModify", 1, RegistryValueKind.DWord);
            key?.SetValue("NoRepair", 1, RegistryValueKind.DWord);
            key?.SetValue("EstimatedSize", (int)Math.Max(1, totalBytes / 1024), RegistryValueKind.DWord);

            ReportProgress(100, "Done!");
        });
    }

    private async Task RunUninstallAsync()
    {
        await Task.Run(() =>
        {
            ReportProgress(25, "Removing shortcuts...");
            var startMenuDir = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.Programs),
                _manifest.ShortcutName);
            if (Directory.Exists(startMenuDir))
            {
                try { Directory.Delete(startMenuDir, recursive: true); } catch { }
            }
            var desktopLnk = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.DesktopDirectory),
                $"{_manifest.ShortcutName}.lnk");
            if (File.Exists(desktopLnk))
            {
                try { File.Delete(desktopLnk); } catch { }
            }

            ReportProgress(60, "Removing Windows registry entries...");
            try
            {
                Registry.CurrentUser.DeleteSubKeyTree($@"Software\Microsoft\Windows\CurrentVersion\Uninstall\{_manifest.UninstallKey}", throwOnMissingSubKey: false);
            }
            catch { }

            ReportProgress(90, "Scheduling folder cleanup...");
            var pid = Environment.ProcessId;
            var ps = $"Wait-Process -Id {pid} -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 400; Remove-Item -LiteralPath '{EscapePs(_installDir)}' -Recurse -Force -ErrorAction SilentlyContinue";
            Process.Start(new ProcessStartInfo
            {
                FileName = "powershell.exe",
                Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -Command \"{ps}\"",
                CreateNoWindow = true,
                UseShellExecute = false
            });
            ReportProgress(100, "Done!");
        });
    }

    private static void CreateShortcut(string lnkPath, string target, string args, string workdir, string desc)
    {
        var ps = $"$s=(New-Object -ComObject WScript.Shell).CreateShortcut('{EscapePs(lnkPath)}');" +
                 $"$s.TargetPath='{EscapePs(target)}';" +
                 $"$s.Arguments='{EscapePs(args)}';" +
                 $"$s.WorkingDirectory='{EscapePs(workdir)}';" +
                 $"$s.IconLocation='{EscapePs(target)},0';" +
                 $"$s.Description='{EscapePs(desc)}';" +
                 "$s.Save()";
        using var proc = Process.Start(new ProcessStartInfo
        {
            FileName = "powershell.exe",
            Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -Command \"{ps}\"",
            CreateNoWindow = true,
            UseShellExecute = false
        });
        proc?.WaitForExit(15000);
    }

    private static string EscapePs(string s) => s.Replace("'", "''");

    private void LaunchInstalledApp()
    {
        var target = Path.Combine(_installDir, _manifest.EntryExe);
        if (File.Exists(target))
        {
            Process.Start(new ProcessStartInfo
            {
                FileName = target,
                WorkingDirectory = _installDir,
                UseShellExecute = true
            });
        }
    }

    private void CleanupStagingAndExit()
    {
        if (!_isUninstall && _sourceDir.Contains("tdrive-setup-stage-", StringComparison.OrdinalIgnoreCase))
        {
            var pid = Environment.ProcessId;
            var stageRoot = Directory.GetParent(_sourceDir)?.FullName ?? _sourceDir;
            var ps = $"Wait-Process -Id {pid} -ErrorAction SilentlyContinue; Start-Sleep -Milliseconds 400; Remove-Item -LiteralPath '{EscapePs(stageRoot)}' -Recurse -Force -ErrorAction SilentlyContinue";
            try
            {
                Process.Start(new ProcessStartInfo
                {
                    FileName = "powershell.exe",
                    Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -Command \"{ps}\"",
                    CreateNoWindow = true,
                    UseShellExecute = false
                });
            }
            catch { }
        }
        Application.Current.Exit();
    }
}
