using System.Diagnostics;
using System.IO.Compression;
using System.Net.Http.Headers;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace TDrive.WinUI;

public sealed class ReleaseAssetInfo
{
    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("size")]
    public long Size { get; set; }

    [JsonPropertyName("browser_download_url")]
    public string DownloadUrl { get; set; } = string.Empty;

    [JsonPropertyName("sha256")]
    public string Sha256 { get; set; } = string.Empty;

    [JsonPropertyName("kind")]
    public string Kind { get; set; } = string.Empty;
}

public sealed class ReleaseUpdateInfo
{
    public string Version { get; init; } = string.Empty;
    public string TagName { get; init; } = string.Empty;
    public string HtmlUrl { get; init; } = string.Empty;
    public string ReleaseNotes { get; init; } = string.Empty;
    public ReleaseAssetInfo? Asset { get; init; }
    public bool IsInstalledMode { get; init; }
    public bool Mandatory { get; init; }
    public string? MinVersion { get; init; }
    public string? ChangelogUrl { get; init; }
}

public static class AutoUpdater
{
    private const string LatestReleaseUrl = "https://api.github.com/repos/Coobyk/tdrive/releases/latest";
    private const string AllowedDownloadPrefix = "https://github.com/Coobyk/tdrive/releases/download/";
    private const string SignedManifestAssetName = "tdrive-update-manifest.json";

    private static readonly HttpClient Http = CreateClient();

    private static HttpClient CreateClient()
    {
        var client = new HttpClient { Timeout = TimeSpan.FromSeconds(15) };
        client.DefaultRequestHeaders.Accept.Add(new MediaTypeWithQualityHeaderValue("application/vnd.github+json"));
        client.DefaultRequestHeaders.UserAgent.ParseAdd($"TDrive-WinUI/{CurrentVersion()}");
        return client;
    }

    public static string CurrentVersion()
    {
        var v = NativeCore.Version();
        return string.IsNullOrWhiteSpace(v) || v == "unknown" ? "0.0.0" : v.TrimStart('v');
    }

    public static bool IsInstalledCopy() =>
        File.Exists(Path.Combine(AppContext.BaseDirectory, "setup-manifest.json"))
        || File.Exists(Path.Combine(AppContext.BaseDirectory, "Uninstall.exe"));

    public static bool IsMsiInstall() =>
        AppContext.BaseDirectory.Contains("\\Program Files\\TDrive WinUI", StringComparison.OrdinalIgnoreCase);

    public static bool IsNewerVersion(string latestRaw, string currentRaw)
    {
        if (!TryParseSemVer(latestRaw, out var latest) || !TryParseSemVer(currentRaw, out var current))
        {
            return false;
        }
        return latest > current;
    }

    private static bool TryParseSemVer(string raw, out Version version)
    {
        var clean = raw.Trim().TrimStart('v');
        var dash = clean.IndexOfAny(['-', '+']);
        if (dash >= 0) clean = clean[..dash];
        return Version.TryParse(clean, out version!);
    }

    private static string[] PreferredArtifactKinds()
    {
        var installed = IsInstalledCopy();
        var isMsi = IsMsiInstall();
        if (isMsi)
        {
            return ["winui-msi", "winui-setup"];
        }
        if (installed)
        {
            return ["winui-setup", "winui-msi"];
        }
        return ["winui-portable", "winui-setup", "winui-msi"];
    }

    private static string RequiredString(JsonElement obj, string property)
    {
        if (!obj.TryGetProperty(property, out var value) || value.ValueKind != JsonValueKind.String)
        {
            throw new InvalidOperationException($"Signed update manifest response is missing {property}.");
        }
        return value.GetString() ?? string.Empty;
    }

    public static async Task<ReleaseUpdateInfo?> CheckForUpdateAsync(CancellationToken ct = default)
    {
        using var resp = await Http.GetAsync(LatestReleaseUrl, ct);
        resp.EnsureSuccessStatusCode();
        await using var stream = await resp.Content.ReadAsStreamAsync(ct);
        using var doc = await JsonDocument.ParseAsync(stream, cancellationToken: ct);
        var root = doc.RootElement;

        var tag = root.TryGetProperty("tag_name", out var t) ? (t.GetString() ?? "") : "";
        var latestVer = tag.TrimStart('v');
        if (!IsNewerVersion(latestVer, CurrentVersion()))
        {
            return null;
        }

        var htmlUrl = root.TryGetProperty("html_url", out var h) ? (h.GetString() ?? "") : "";
        var body = root.TryGetProperty("body", out var b) ? (b.GetString() ?? "") : "";
        var assets = root.TryGetProperty("assets", out var a)
            ? (JsonSerializer.Deserialize<List<ReleaseAssetInfo>>(a.GetRawText()) ?? [])
            : [];
        var manifestAsset = assets.FirstOrDefault(x => x.Name == SignedManifestAssetName)
            ?? throw new InvalidOperationException("The newer release has no signed update manifest; automatic update is refused.");
        if (!manifestAsset.DownloadUrl.StartsWith(AllowedDownloadPrefix, StringComparison.OrdinalIgnoreCase))
        {
            throw new InvalidOperationException($"Refusing untrusted manifest URL: {manifestAsset.DownloadUrl}");
        }

        var manifestBytes = await Http.GetByteArrayAsync(manifestAsset.DownloadUrl, ct);
        var manifestJson = Encoding.UTF8.GetString(manifestBytes);
        var verified = NativeCore.UpdateVerifyManifest(manifestJson, CurrentVersion(), PreferredArtifactKinds());
        if (!verified.Ok || verified.Json is null)
        {
            throw new InvalidOperationException(verified.Error ?? "Signed update manifest verification failed.");
        }

        using var verifiedDoc = JsonDocument.Parse(verified.Json);
        var verifiedRoot = verifiedDoc.RootElement;
        if (!verifiedRoot.TryGetProperty("update", out var updateEl) || updateEl.ValueKind != JsonValueKind.Object)
        {
            return null;
        }

        var version = RequiredString(updateEl, "version");
        var manifestTag = RequiredString(updateEl, "tag");
        if (!string.Equals(version, latestVer, StringComparison.OrdinalIgnoreCase)
            || !string.Equals(manifestTag, tag, StringComparison.Ordinal))
        {
            throw new InvalidOperationException("The signed update manifest does not match the latest GitHub release.");
        }

        ReleaseAssetInfo? artifact = null;
        if (updateEl.TryGetProperty("artifact", out var artifactEl) && artifactEl.ValueKind == JsonValueKind.Object)
        {
            artifact = new ReleaseAssetInfo
            {
                Name = RequiredString(artifactEl, "name"),
                DownloadUrl = RequiredString(artifactEl, "url"),
                Sha256 = RequiredString(artifactEl, "sha256"),
                Kind = RequiredString(artifactEl, "kind"),
                Size = artifactEl.TryGetProperty("size", out var sizeEl) && sizeEl.TryGetInt64(out var size) ? size : 0,
            };
            if (!artifact.DownloadUrl.StartsWith(AllowedDownloadPrefix, StringComparison.OrdinalIgnoreCase))
            {
                throw new InvalidOperationException($"Refusing untrusted download URL in signed manifest: {artifact.DownloadUrl}");
            }
        }

        return new ReleaseUpdateInfo
        {
            Version = version,
            TagName = manifestTag,
            HtmlUrl = htmlUrl,
            ReleaseNotes = body,
            Asset = artifact,
            IsInstalledMode = IsInstalledCopy(),
            Mandatory = updateEl.TryGetProperty("mandatory", out var mandatoryEl) && mandatoryEl.GetBoolean(),
            MinVersion = updateEl.TryGetProperty("min_version", out var minEl) && minEl.ValueKind == JsonValueKind.String ? minEl.GetString() : null,
            ChangelogUrl = updateEl.TryGetProperty("changelog_url", out var changelogEl) && changelogEl.ValueKind == JsonValueKind.String ? changelogEl.GetString() : null,
        };
    }

    public static async Task<string> DownloadUpdateAsync(
        ReleaseUpdateInfo update,
        IProgress<(long Downloaded, long Total)> progress,
        CancellationToken ct)
    {
        if (update.Asset is null)
        {
            throw new InvalidOperationException("No Windows WinUI 3 artifact was selected by the signed update manifest.");
        }
        if (!update.Asset.DownloadUrl.StartsWith(AllowedDownloadPrefix, StringComparison.OrdinalIgnoreCase))
        {
            throw new InvalidOperationException($"Refusing untrusted download URL: {update.Asset.DownloadUrl}");
        }
        if (string.IsNullOrWhiteSpace(update.Asset.Sha256) || update.Asset.Size <= 0)
        {
            throw new InvalidOperationException("The signed update manifest did not provide a valid artifact digest and size.");
        }

        var dir = Path.Combine(Path.GetTempPath(), "tdrive-winui-update");
        Directory.CreateDirectory(dir);
        var destPath = Path.Combine(dir, update.Asset.Name);

        using var downloadClient = new HttpClient { Timeout = TimeSpan.FromMinutes(10) };
        downloadClient.DefaultRequestHeaders.UserAgent.ParseAdd($"TDrive-WinUI/{CurrentVersion()}");

        using var resp = await downloadClient.GetAsync(update.Asset.DownloadUrl, HttpCompletionOption.ResponseHeadersRead, ct);
        resp.EnsureSuccessStatusCode();
        var total = resp.Content.Headers.ContentLength ?? update.Asset.Size;

        await using (var remote = await resp.Content.ReadAsStreamAsync(ct))
        await using (var local = new FileStream(destPath, FileMode.Create, FileAccess.Write, FileShare.None, 65536, useAsync: true))
        {
            var buf = new byte[65536];
            long downloaded = 0;
            int read;
            while ((read = await remote.ReadAsync(buf, ct)) > 0)
            {
                await local.WriteAsync(buf.AsMemory(0, read), ct);
                downloaded += read;
                progress.Report((downloaded, total));
            }
        }

        var verified = NativeCore.UpdateVerifyArtifact(destPath, update.Asset.Sha256, update.Asset.Size);
        if (!verified.Ok)
        {
            File.Delete(destPath);
            throw new InvalidOperationException($"Downloaded update failed verification: {verified.Error ?? "digest mismatch"}");
        }

        return destPath;
    }

    /// <summary>
    /// Spawns a detached updater script that waits for this process to exit, installs the update
    /// (either via NSIS silent upgrade or portable zip extraction), and relaunches TDrive.WinUI.exe.
    /// Caller must dispose NativeCore and exit immediately after calling this method.
    /// </summary>
    public static void LaunchInstallerAndRelaunch(string downloadedPath, ReleaseUpdateInfo update)
    {
        var pid = Environment.ProcessId;
        var appDir = AppContext.BaseDirectory.TrimEnd('\\', '/');
        var exePath = Path.Combine(appDir, "TDrive.WinUI.exe");
        var scriptDir = Path.Combine(Path.GetTempPath(), "tdrive-winui-update");
        Directory.CreateDirectory(scriptDir);
        var scriptPath = Path.Combine(scriptDir, $"apply-update-{pid}.ps1");

        var replacementInstaller = update.IsInstalledMode
            && !downloadedPath.Contains("-portable-", StringComparison.OrdinalIgnoreCase);
        if (replacementInstaller)
        {
            var rollback = NativeCore.UpdateBeginRollback(appDir, CurrentVersion(), update.Version);
            if (!rollback.Ok)
            {
                throw new InvalidOperationException($"Could not prepare rollback backup; update was not started: {rollback.Error}");
            }
        }

        string script;
        if (downloadedPath.EndsWith(".msi", StringComparison.OrdinalIgnoreCase))
        {
            script = $@"
$ErrorActionPreference = 'SilentlyContinue'
Wait-Process -Id {pid} -Timeout 30
Start-Sleep -Milliseconds 400
Start-Process -FilePath 'msiexec.exe' -ArgumentList '/i','""{EscapePs(downloadedPath)}""','/passive','/norestart' -Verb RunAs -Wait
if (Test-Path -LiteralPath '{EscapePs(exePath)}') {{
    Start-Process -FilePath '{EscapePs(exePath)}'
}}
Remove-Item -LiteralPath '{EscapePs(downloadedPath)}' -Force
Remove-Item -LiteralPath $MyInvocation.MyCommand.Path -Force
";
        }
        else if (downloadedPath.Contains("-portable-", StringComparison.OrdinalIgnoreCase) && downloadedPath.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
        {
            script = $@"
$ErrorActionPreference = 'SilentlyContinue'
Wait-Process -Id {pid} -Timeout 30
Start-Sleep -Milliseconds 400
Start-Process -FilePath '{EscapePs(downloadedPath)}'
Remove-Item -LiteralPath $MyInvocation.MyCommand.Path -Force
";
        }
        else if (downloadedPath.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
        {
            var installExe = Path.Combine(
                Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
                "Programs", "TDrive WinUI", "TDrive.WinUI.exe");
            var relaunchPath = update.IsInstalledMode ? exePath : installExe;
            script = $@"
$ErrorActionPreference = 'SilentlyContinue'
Wait-Process -Id {pid} -Timeout 30
Start-Sleep -Milliseconds 400
Start-Process -FilePath '{EscapePs(downloadedPath)}' -ArgumentList '/S' -Wait
if (Test-Path -LiteralPath '{EscapePs(relaunchPath)}') {{
    Start-Process -FilePath '{EscapePs(relaunchPath)}'
}}
Remove-Item -LiteralPath '{EscapePs(downloadedPath)}' -Force
Remove-Item -LiteralPath $MyInvocation.MyCommand.Path -Force
";
        }
        else if (downloadedPath.EndsWith(".zip", StringComparison.OrdinalIgnoreCase))
        {
            var extractDir = Path.Combine(scriptDir, $"stage-{update.Version}");
            if (Directory.Exists(extractDir)) Directory.Delete(extractDir, recursive: true);
            ZipFile.ExtractToDirectory(downloadedPath, extractDir, overwriteFiles: true);

            script = $@"
$ErrorActionPreference = 'SilentlyContinue'
Wait-Process -Id {pid} -Timeout 30
Start-Sleep -Milliseconds 500
Copy-Item -Path '{EscapePs(extractDir)}\*' -Destination '{EscapePs(appDir)}' -Recurse -Force
if (Test-Path -LiteralPath '{EscapePs(exePath)}') {{
    Start-Process -FilePath '{EscapePs(exePath)}'
}}
Remove-Item -LiteralPath '{EscapePs(extractDir)}' -Recurse -Force
Remove-Item -LiteralPath '{EscapePs(downloadedPath)}' -Force
Remove-Item -LiteralPath $MyInvocation.MyCommand.Path -Force
";
        }
        else
        {
            Process.Start(new ProcessStartInfo(update.HtmlUrl) { UseShellExecute = true });
            return;
        }

        File.WriteAllText(scriptPath, script);
        Process.Start(new ProcessStartInfo
        {
            FileName = "powershell.exe",
            Arguments = $"-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{scriptPath}\"",
            CreateNoWindow = true,
            UseShellExecute = false
        });
    }

    private static string EscapePs(string s) => s.Replace("'", "''");
}
