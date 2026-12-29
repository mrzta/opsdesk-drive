using System.Diagnostics;
using System.Net;
using System.Net.Http;
using System.Net.Http.Headers;
using System.Reflection;
using System.Security.Cryptography;
using System.Text.Json;
using System.Text.RegularExpressions;

namespace OpsDeskDrive.Services;

public enum UpdateCheckStatus
{
    UpToDate,
    UpdateAvailable,
    AuthRequired,
    Error,
}

public sealed record ReleaseUpdateInfo(
    string TagName,
    Version ParsedVersion,
    string AssetName,
    string AssetApiUrl,
    string BrowserDownloadUrl,
    long AssetSizeBytes,
    string ExpectedSha256,
    string HtmlUrl,
    string ReleaseNotes);

public sealed record UpdateCheckResult(
    UpdateCheckStatus Status,
    Version CurrentVersion,
    ReleaseUpdateInfo? Release,
    string Message);

/// <summary>
/// Checks GitHub Releases for newer OpsDesk Drive Windows installers, downloads the installer
/// (supporting both public and private repos via optional read-only GitHub token), verifies
/// SHA-256 strictly before execution, and launches Inno Setup silently with auto-relaunch.
/// </summary>
public static class AutoUpdateService
{
    private static readonly HttpClient ApiHttpClient = CreateApiClient();
    private static readonly HttpClient DownloadNoRedirectClient = CreateDownloadClient(allowAutoRedirect: false);
    private static readonly HttpClient DownloadFollowClient = CreateDownloadClient(allowAutoRedirect: true);

    private static HttpClient CreateApiClient()
    {
        var client = new HttpClient { Timeout = TimeSpan.FromSeconds(15) };
        client.DefaultRequestHeaders.UserAgent.ParseAdd($"OpsDeskDrive/{GetCurrentVersionString()}");
        client.DefaultRequestHeaders.Accept.Add(new MediaTypeWithQualityHeaderValue("application/vnd.github+json"));
        client.DefaultRequestHeaders.Add("X-GitHub-Api-Version", "2022-11-28");
        return client;
    }

    private static HttpClient CreateDownloadClient(bool allowAutoRedirect)
    {
        var handler = new HttpClientHandler
        {
            AllowAutoRedirect = allowAutoRedirect,
            AutomaticDecompression = DecompressionMethods.None,
        };
        var client = new HttpClient(handler) { Timeout = TimeSpan.FromMinutes(15) };
        client.DefaultRequestHeaders.UserAgent.ParseAdd($"OpsDeskDrive/{GetCurrentVersionString()}");
        return client;
    }

    public static Version GetCurrentVersion()
    {
        var asm = Assembly.GetExecutingAssembly();
        var infoVer = asm.GetCustomAttribute<AssemblyInformationalVersionAttribute>()?.InformationalVersion;
        if (!string.IsNullOrWhiteSpace(infoVer) && TryParseSemVer(infoVer, out var parsedInfo))
        {
            return parsedInfo;
        }

        var asmVer = asm.GetName().Version;
        if (asmVer is not null)
        {
            return new Version(
                Math.Max(0, asmVer.Major),
                Math.Max(0, asmVer.Minor),
                Math.Max(0, asmVer.Build));
        }

        return new Version(0, 1, 0);
    }

    public static string GetCurrentVersionString()
    {
        var v = GetCurrentVersion();
        return $"v{v.Major}.{v.Minor}.{v.Build}";
    }

    public static bool TryParseSemVer(string raw, out Version version)
    {
        version = new Version(0, 0, 0);
        if (string.IsNullOrWhiteSpace(raw))
        {
            return false;
        }

        // Strip leading 'v', build metadata '+...', and pre-release '-...'
        var trimmed = raw.Trim();
        if (trimmed.StartsWith('v') || trimmed.StartsWith('V'))
        {
            trimmed = trimmed[1..];
        }

        var plusIdx = trimmed.IndexOf('+');
        if (plusIdx >= 0)
        {
            trimmed = trimmed[..plusIdx];
        }

        var dashIdx = trimmed.IndexOf('-');
        if (dashIdx >= 0)
        {
            trimmed = trimmed[..dashIdx];
        }

        var parts = trimmed.Split('.');
        if (parts.Length < 2 || parts.Length > 4)
        {
            return false;
        }

        if (!int.TryParse(parts[0], out var major) ||
            !int.TryParse(parts[1], out var minor))
        {
            return false;
        }

        var patch = 0;
        if (parts.Length >= 3 && !int.TryParse(parts[2], out patch))
        {
            return false;
        }

        if (major < 0 || minor < 0 || patch < 0)
        {
            return false;
        }

        version = new Version(major, minor, patch);
        return true;
    }

    public static bool IsNewerVersion(string latestTag, Version currentVersion)
    {
        if (!TryParseSemVer(latestTag, out var latest))
        {
            return false;
        }

        var curNorm = new Version(
            Math.Max(0, currentVersion.Major),
            Math.Max(0, currentVersion.Minor),
            Math.Max(0, currentVersion.Build));

        return latest > curNorm;
    }

    public static string? ExtractSha256FromRelease(string? assetDigest, string? releaseBody, string assetName)
    {
        if (!string.IsNullOrWhiteSpace(assetDigest))
        {
            var d = assetDigest.Trim();
            if (d.StartsWith("sha256:", StringComparison.OrdinalIgnoreCase))
            {
                d = d["sha256:".Length..].Trim();
            }
            if (IsHexSha256(d))
            {
                return d.ToLowerInvariant();
            }
        }

        if (!string.IsNullOrWhiteSpace(releaseBody))
        {
            var escapedName = Regex.Escape(assetName);
            var match = Regex.Match(
                releaseBody,
                $@"(?<hash>[0-9a-fA-F]{{64}})\s+{escapedName}",
                RegexOptions.IgnoreCase);
            if (match.Success)
            {
                return match.Groups["hash"].Value.ToLowerInvariant();
            }
        }

        return null;
    }

    private static bool IsHexSha256(string s)
    {
        if (s.Length != 64)
        {
            return false;
        }

        foreach (var ch in s)
        {
            var ok = (ch >= '0' && ch <= '9') ||
                     (ch >= 'a' && ch <= 'f') ||
                     (ch >= 'A' && ch <= 'F');
            if (!ok)
            {
                return false;
            }
        }

        return true;
    }

    /// <summary>Only plain "owner/repo" names, so that the text cannot point anywhere else.</summary>
    public static bool IsValidRepo(string? repo) =>
        repo is not null &&
        Regex.IsMatch(repo, @"\A[A-Za-z0-9][A-Za-z0-9-]{0,38}/(?!\.{1,2}\z)[A-Za-z0-9._-]{1,100}\z");

    private static Uri RequireHttps(Uri? url) =>
        url is { IsAbsoluteUri: true } && url.Scheme == Uri.UriSchemeHttps
            ? url
            : throw new InvalidOperationException("Refusing update: the download is not over HTTPS.");

    public static async Task<UpdateCheckResult> CheckForUpdateAsync(
        string repo,
        string? githubToken,
        CancellationToken ct = default)
    {
        var current = GetCurrentVersion();
        var cleanRepo = (repo ?? string.Empty).Trim().Trim('/');
        if (!IsValidRepo(cleanRepo))
        {
            return new UpdateCheckResult(
                UpdateCheckStatus.Error,
                current,
                null,
                "Invalid GitHub repository format. Expected 'owner/repo'.");
        }

        var url = $"https://api.github.com/repos/{cleanRepo}/releases/latest";
        using var req = new HttpRequestMessage(HttpMethod.Get, url);
        if (!string.IsNullOrWhiteSpace(githubToken))
        {
            req.Headers.Authorization = new AuthenticationHeaderValue("Bearer", githubToken.Trim());
        }

        try
        {
            using var resp = await ApiHttpClient.SendAsync(req, ct);
            if (resp.StatusCode == HttpStatusCode.Unauthorized || resp.StatusCode == HttpStatusCode.Forbidden)
            {
                return new UpdateCheckResult(
                    UpdateCheckStatus.AuthRequired,
                    current,
                    null,
                    "GitHub authentication failed. Add a read-only GitHub token (Contents: Read-only) in Update Settings.");
            }

            if (resp.StatusCode == HttpStatusCode.NotFound)
            {
                var hint = string.IsNullOrWhiteSpace(githubToken)
                    ? "Private repository or no releases found. Add a read-only GitHub token (Contents: Read-only) in Update Settings."
                    : "No published GitHub release found (or token lacks Contents: Read-only permission).";
                return new UpdateCheckResult(
                    string.IsNullOrWhiteSpace(githubToken) ? UpdateCheckStatus.AuthRequired : UpdateCheckStatus.Error,
                    current,
                    null,
                    hint);
            }

            if (!resp.IsSuccessStatusCode)
            {
                return new UpdateCheckResult(
                    UpdateCheckStatus.Error,
                    current,
                    null,
                    $"GitHub Releases API returned HTTP {(int)resp.StatusCode}.");
            }

            await using var stream = await resp.Content.ReadAsStreamAsync(ct);
            using var doc = await JsonDocument.ParseAsync(stream, cancellationToken: ct);
            var root = doc.RootElement;

            var tagName = root.TryGetProperty("tag_name", out var tagEl) ? tagEl.GetString() ?? "" : "";
            var htmlUrl = root.TryGetProperty("html_url", out var htmlEl) ? htmlEl.GetString() ?? "" : "";
            var body = root.TryGetProperty("body", out var bodyEl) ? bodyEl.GetString() ?? "" : "";

            if (!TryParseSemVer(tagName, out var latestVersion))
            {
                return new UpdateCheckResult(
                    UpdateCheckStatus.Error,
                    current,
                    null,
                    $"Latest release tag '{tagName}' is not a valid version.");
            }

            if (!IsNewerVersion(tagName, current))
            {
                return new UpdateCheckResult(
                    UpdateCheckStatus.UpToDate,
                    current,
                    null,
                    $"You are up to date (v{current.Major}.{current.Minor}.{current.Build}).");
            }

            if (!root.TryGetProperty("assets", out var assetsEl) || assetsEl.ValueKind != JsonValueKind.Array)
            {
                return new UpdateCheckResult(
                    UpdateCheckStatus.Error,
                    current,
                    null,
                    $"Release {tagName} has no installer assets.");
            }

            JsonElement? chosenAsset = null;
            foreach (var asset in assetsEl.EnumerateArray())
            {
                var name = asset.TryGetProperty("name", out var nEl) ? nEl.GetString() ?? "" : "";
                if (name.StartsWith("OpsDeskDrive-Setup-x64-", StringComparison.OrdinalIgnoreCase) &&
                    name.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
                {
                    chosenAsset = asset;
                    break;
                }
            }

            if (chosenAsset is null)
            {
                return new UpdateCheckResult(
                    UpdateCheckStatus.Error,
                    current,
                    null,
                    $"Release {tagName} does not contain an OpsDeskDrive-Setup-x64-*.exe installer.");
            }

            var a = chosenAsset.Value;
            var assetName = a.GetProperty("name").GetString()!;
            var assetApiUrl = a.TryGetProperty("url", out var apiUrlEl) ? apiUrlEl.GetString() ?? "" : "";
            var browserUrl = a.TryGetProperty("browser_download_url", out var dlEl) ? dlEl.GetString() ?? "" : "";
            var sizeBytes = a.TryGetProperty("size", out var szEl) ? szEl.GetInt64() : 0L;
            var digest = a.TryGetProperty("digest", out var digEl) ? digEl.GetString() : null;

            var expectedSha256 = ExtractSha256FromRelease(digest, body, assetName);
            if (string.IsNullOrWhiteSpace(expectedSha256))
            {
                return new UpdateCheckResult(
                    UpdateCheckStatus.Error,
                    current,
                    null,
                    $"Release {tagName} is missing a SHA-256 digest for {assetName}; refusing unverified update.");
            }

            var info = new ReleaseUpdateInfo(
                tagName,
                latestVersion,
                assetName,
                assetApiUrl,
                browserUrl,
                sizeBytes,
                expectedSha256,
                htmlUrl,
                body);

            return new UpdateCheckResult(
                UpdateCheckStatus.UpdateAvailable,
                current,
                info,
                $"Update available: OpsDesk Drive {tagName} (current: v{current.Major}.{current.Minor}.{current.Build}).");
        }
        catch (OperationCanceledException)
        {
            throw;
        }
        catch (Exception ex)
        {
            return new UpdateCheckResult(
                UpdateCheckStatus.Error,
                current,
                null,
                ErrorText.FormatError(ex));
        }
    }

    public static async Task<string> DownloadAndVerifyInstallerAsync(
        ReleaseUpdateInfo release,
        string? githubToken,
        IProgress<double>? progress = null,
        CancellationToken ct = default)
    {
        if (!IsHexSha256(release.ExpectedSha256))
        {
            throw new InvalidOperationException("Refusing update: release SHA-256 digest is missing or invalid.");
        }

        var safeFileName = Path.GetFileName(release.AssetName);
        if (string.IsNullOrWhiteSpace(safeFileName) || !safeFileName.EndsWith(".exe", StringComparison.OrdinalIgnoreCase))
        {
            throw new InvalidOperationException("Invalid installer filename.");
        }

        // Not the shared temporary folder, where other programs write and clean up.
        var updateDir = Path.Combine(AppSettingsService.AppDataDir, "Updates");
        Directory.CreateDirectory(updateDir);

        var finalPath = Path.Combine(updateDir, safeFileName);
        DeleteOtherInstallers(updateDir, finalPath);
        if (File.Exists(finalPath) && VerifyFileSha256(finalPath, release.ExpectedSha256))
        {
            progress?.Report(1.0);
            return finalPath;
        }

        var partPath = finalPath + ".part";
        try
        {
            using var response = await SendAssetDownloadRequestAsync(release, githubToken, ct);
            response.EnsureSuccessStatusCode();

            var totalBytes = response.Content.Headers.ContentLength ?? release.AssetSizeBytes;
            await using var netStream = await response.Content.ReadAsStreamAsync(ct);
            await using var fileStream = new FileStream(partPath, FileMode.Create, FileAccess.Write, FileShare.None, 81920, useAsync: true);
            using var hasher = IncrementalHash.CreateHash(HashAlgorithmName.SHA256);

            var buffer = new byte[81920];
            long downloaded = 0;
            int read;
            while ((read = await netStream.ReadAsync(buffer, ct)) > 0)
            {
                await fileStream.WriteAsync(buffer.AsMemory(0, read), ct);
                hasher.AppendData(buffer, 0, read);
                downloaded += read;

                if (totalBytes > 0)
                {
                    progress?.Report(Math.Clamp((double)downloaded / totalBytes, 0.0, 1.0));
                }
            }

            await fileStream.FlushAsync(ct);
            fileStream.Close();

            var actualBytes = hasher.GetHashAndReset();
            var expectedBytes = Convert.FromHexString(release.ExpectedSha256);
            if (!CryptographicOperations.FixedTimeEquals(actualBytes, expectedBytes))
            {
                var actualHex = Convert.ToHexString(actualBytes).ToLowerInvariant();
                throw new InvalidOperationException(
                    $"Installer SHA-256 mismatch! Expected {release.ExpectedSha256}, got {actualHex}.");
            }

            if (File.Exists(finalPath))
            {
                File.Delete(finalPath);
            }
            File.Move(partPath, finalPath);
            progress?.Report(1.0);
            return finalPath;
        }
        catch
        {
            try
            {
                if (File.Exists(partPath))
                {
                    File.Delete(partPath);
                }
            }
            catch
            {
                // Best-effort cleanup.
            }
            throw;
        }
    }

    private static void DeleteOtherInstallers(string dir, string keep)
    {
        foreach (var old in Directory.EnumerateFiles(dir, "OpsDeskDrive-Setup-*.exe"))
        {
            try
            {
                if (!old.Equals(keep, StringComparison.OrdinalIgnoreCase))
                {
                    File.Delete(old);
                }
            }
            catch
            {
                // Still running; removed with the next update.
            }
        }
    }

    private static async Task<HttpResponseMessage> SendAssetDownloadRequestAsync(
        ReleaseUpdateInfo release,
        string? githubToken,
        CancellationToken ct)
    {
        if (string.IsNullOrWhiteSpace(githubToken))
        {
            return await GetOverHttpsAsync(new Uri(release.BrowserDownloadUrl), ct);
        }

        // Private GitHub Releases require requesting the Asset API URL with Accept: application/octet-stream
        // and Bearer auth, then following the 302 redirect WITHOUT forwarding the Authorization header.
        var apiUrl = RequireHttps(new Uri(release.AssetApiUrl));
        using var apiReq = new HttpRequestMessage(HttpMethod.Get, apiUrl);
        apiReq.Headers.Authorization = new AuthenticationHeaderValue("Bearer", githubToken.Trim());
        apiReq.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/octet-stream"));

        var initialResp = await DownloadNoRedirectClient.SendAsync(apiReq, HttpCompletionOption.ResponseHeadersRead, ct);
        if (initialResp.StatusCode is HttpStatusCode.Found or HttpStatusCode.MovedPermanently
            or HttpStatusCode.TemporaryRedirect or HttpStatusCode.PermanentRedirect or HttpStatusCode.SeeOther)
        {
            var redirectUri = initialResp.Headers.Location
                ?? throw new InvalidOperationException("GitHub asset redirect did not include a Location header.");
            initialResp.Dispose();

            return await GetOverHttpsAsync(new Uri(apiUrl, redirectUri), ct);
        }

        return initialResp;
    }

    private static async Task<HttpResponseMessage> GetOverHttpsAsync(Uri url, CancellationToken ct)
    {
        var response = await DownloadFollowClient.GetAsync(
            RequireHttps(url), HttpCompletionOption.ResponseHeadersRead, ct);
        try
        {
            // Where the redirects ended.
            RequireHttps(response.RequestMessage?.RequestUri);
            return response;
        }
        catch
        {
            response.Dispose();
            throw;
        }
    }

    private static bool VerifyFileSha256(string path, string expectedHex)
    {
        try
        {
            using var fs = File.OpenRead(path);
            return HasSha256(fs, expectedHex);
        }
        catch
        {
            return false;
        }
    }

    private static bool HasSha256(Stream contents, string expectedHex) =>
        IsHexSha256(expectedHex) &&
        CryptographicOperations.FixedTimeEquals(SHA256.HashData(contents), Convert.FromHexString(expectedHex));

    /// <summary>The changes listed in the notes of a release, one per line.</summary>
    public static async Task<string> GetWhatsNewAsync(string repo, string? githubToken, string tag, CancellationToken ct)
    {
        if (!IsValidRepo(repo))
        {
            return string.Empty;
        }
        using var request = new HttpRequestMessage(
            HttpMethod.Get, $"https://api.github.com/repos/{repo}/releases/tags/{Uri.EscapeDataString(tag)}");
        if (!string.IsNullOrWhiteSpace(githubToken))
        {
            request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", githubToken);
        }
        using var response = await ApiHttpClient.SendAsync(request, ct);
        response.EnsureSuccessStatusCode();
        using var release = JsonDocument.Parse(await response.Content.ReadAsStringAsync(ct));
        // Missing or null for a release without notes.
        var notes = release.RootElement.TryGetProperty("body", out var body) ? body.GetString() : null;
        return ExtractChanges(notes ?? string.Empty);
    }

    public static string ExtractChanges(string notes)
    {
        var lines = notes.ReplaceLineEndings("\n").Split('\n')
            .SkipWhile(line => !line.StartsWith("### What's New", StringComparison.OrdinalIgnoreCase))
            .Skip(1)
            .TakeWhile(line => !line.StartsWith("###", StringComparison.Ordinal))
            .Select(line => line.Trim())
            .Where(line => line.Length > 0)
            .Select(line => line.StartsWith("- ", StringComparison.Ordinal) || line.StartsWith("* ", StringComparison.Ordinal)
                ? "\u2022 " + line[2..]
                : line);
        return string.Join("\n", lines).Replace("`", string.Empty).Replace("**", string.Empty);
    }

    /// <summary>Install a newer release without showing the app window.</summary>
    public static async Task UpdateInBackgroundAsync()
    {
        var settings = AppSettingsService.Load();
        if (!settings.AutoCheckUpdates || !settings.AutoDownloadUpdates || AppWindowIsOpen())
        {
            return;
        }

        using var timeout = new CancellationTokenSource(TimeSpan.FromMinutes(30));
        var token = AppSettingsService.GetGitHubToken(settings);
        var result = await CheckForUpdateAsync(settings.GitHubRepo, token, timeout.Token);
        if (result.Release is null)
        {
            return;
        }

        var installer = await DownloadAndVerifyInstallerAsync(result.Release, token, null, timeout.Token);
        // An open window installs the update itself, when it is not in use.
        if (!AppWindowIsOpen())
        {
            LaunchSilentInstaller(installer, result.Release.ExpectedSha256, openAppAfterwards: false);
        }
    }

    private static bool AppWindowIsOpen()
    {
        using var self = Process.GetCurrentProcess();
        var open = false;
        foreach (var process in Process.GetProcessesByName(self.ProcessName))
        {
            open |= process.Id != self.Id;
            process.Dispose();
        }
        return open;
    }

    public static void LaunchSilentInstaller(
        string verifiedInstallerPath, string expectedSha256, bool openAppAfterwards = true)
    {
        if (!File.Exists(verifiedInstallerPath))
        {
            throw new FileNotFoundException("Verified installer not found.", verifiedInstallerPath);
        }

        // It may have waited for hours. Held open so that it cannot be swapped before it starts.
        using var installer = new FileStream(verifiedInstallerPath, FileMode.Open, FileAccess.Read, FileShare.Read);
        if (!HasSha256(installer, expectedSha256))
        {
            throw new InvalidOperationException("Refusing update: the installer was changed after it was downloaded.");
        }

        var psi = new ProcessStartInfo
        {
            FileName = verifiedInstallerPath,
            Arguments = openAppAfterwards
                ? "/SILENT /CLOSEAPPLICATIONS /NORESTART /SUPPRESSMSGBOXES /LaunchAfterUpdate=1"
                : "/VERYSILENT /CLOSEAPPLICATIONS /NORESTART /SUPPRESSMSGBOXES",
            UseShellExecute = true,
        };

        Process.Start(psi)?.Dispose();
        AppEventLog.Current.LogUpdateInstalled(UpdateInstallStage.Launched, previousVersionRecorded: true);
    }

    /// <summary>
    /// Offline self-checks executed during CI `--smoke-test` to validate version parsing,
    /// SHA-256 digest extraction, and DPAPI token protection on real Windows.
    /// </summary>
    public static void RunSelfCheckForSmokeTest()
    {
        if (ExtractChanges("## v1\n### What's New\r\n- **A** `b`\n\n### SHA-256\nx") != "\u2022 A b")
        {
            throw new InvalidOperationException("Release notes self-check failed.");
        }

        if (!IsNewerVersion("v0.2.0", new Version(0, 1, 9)))
        {
            throw new InvalidOperationException("AutoUpdateService.IsNewerVersion failed for 0.2.0 > 0.1.9");
        }
        if (IsNewerVersion("v0.1.9", new Version(0, 1, 9)))
        {
            throw new InvalidOperationException("AutoUpdateService.IsNewerVersion failed for equal versions");
        }
        if (IsNewerVersion("v0.1.8", new Version(0, 1, 9)))
        {
            throw new InvalidOperationException("AutoUpdateService.IsNewerVersion failed for older version");
        }

        var sampleHash = "aa9028655a068b6ddbdc3d189f05c893882b5db9f6940655fb255240d68975e9";
        var fromDigest = ExtractSha256FromRelease($"sha256:{sampleHash}", null, "OpsDeskDrive-Setup-x64-v0.1.9.exe");
        if (!string.Equals(fromDigest, sampleHash, StringComparison.Ordinal))
        {
            throw new InvalidOperationException("AutoUpdateService digest extraction failed");
        }

        var fromBody = ExtractSha256FromRelease(null, $"### SHA-256\n```\n{sampleHash}  OpsDeskDrive-Setup-x64-v0.1.9.exe\n```", "OpsDeskDrive-Setup-x64-v0.1.9.exe");
        if (!string.Equals(fromBody, sampleHash, StringComparison.Ordinal))
        {
            throw new InvalidOperationException("AutoUpdateService body SHA-256 extraction failed");
        }

        var protectedToken = DpapiSecretStore.ProtectString("ghp_smoke_test_token");
        if (string.IsNullOrEmpty(protectedToken))
        {
            throw new InvalidOperationException("DpapiSecretStore.ProtectString returned null");
        }
        var roundTripped = DpapiSecretStore.UnprotectString(protectedToken);
        if (!string.Equals(roundTripped, "ghp_smoke_test_token", StringComparison.Ordinal))
        {
            throw new InvalidOperationException("DpapiSecretStore round-trip mismatch");
        }
    }
}
