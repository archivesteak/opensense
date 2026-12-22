using System.Net;
using System.Net.Http.Headers;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using Microsoft.Extensions.Logging.Abstractions;
using Microsoft.Extensions.Time.Testing;
using OpenSense.Core.Updates;

namespace OpenSense.Core.Tests;

public sealed class UpdaterTests : IDisposable
{
    private static readonly byte[] SetupBytes = Encoding.UTF8.GetBytes("pretend installer");
    private static readonly string SetupDigest = "sha256:" + Convert.ToHexStringLower(SHA256.HashData(SetupBytes));

    private readonly string _directory = Path.Combine(Path.GetTempPath(), "OpenSense.Tests", Guid.NewGuid().ToString("N"));

    [Theory]
    [InlineData("v1.2.3", true, "1.2.3")]
    [InlineData("0.4.0", true, "0.4.0")]
    [InlineData("v1.2", false, null)]
    [InlineData("v1.2.3-beta", false, null)]
    [InlineData("nightly", false, null)]
    public void Tags_parse_as_three_part_versions(string tag, bool ok, string? expected)
    {
        Assert.Equal(ok, GitHubUpdater.TryParseVersion(tag, out var version));
        if (ok)
            Assert.Equal(Version.Parse(expected!), version);
    }

    [Fact]
    public async Task Newer_release_offers_the_installer_for_installed_copies()
    {
        var update = await Updater(Release("v0.2.0")).CheckAsync(InstallKind.Installer, TestContext.Current.CancellationToken);

        Assert.NotNull(update);
        Assert.Equal(new Version(0, 2, 0), update.Version);
        Assert.Equal("OpenSense-0.2.0-Setup-x64.exe", update.Asset!.Name);
    }

    [Fact]
    public async Task Portable_copies_get_the_zip()
    {
        var update = await Updater(Release("v0.2.0")).CheckAsync(InstallKind.Portable, TestContext.Current.CancellationToken);

        Assert.Equal("OpenSense-0.2.0-Portable-x64.zip", update!.Asset!.Name);
    }

    [Theory]
    [InlineData("v0.1.0")] // same version
    [InlineData("v0.0.9")] // older
    public async Task Same_or_older_release_is_not_an_update(string tag) =>
        Assert.Null(await Updater(Release(tag)).CheckAsync(InstallKind.Installer, TestContext.Current.CancellationToken));

    [Fact]
    public async Task Repository_without_releases_is_not_an_error() =>
        Assert.Null(await Updater(null).CheckAsync(InstallKind.Installer, TestContext.Current.CancellationToken));

    [Fact]
    public void Arm64_machines_pick_arm64_files()
    {
        GitHubAsset[] assets =
        [
            Asset("OpenSense-0.2.0-Setup-x64.exe", null),
            Asset("OpenSense-0.2.0-Setup-arm64.exe", null),
        ];
        Assert.Equal("OpenSense-0.2.0-Setup-arm64.exe", GitHubUpdater.SelectAsset(assets, InstallKind.Installer, Architecture.Arm64)!.Name);
    }

    [Fact]
    public async Task Download_is_verified_against_the_published_digest()
    {
        var updater = Updater(Release("v0.2.0"));
        var update = await updater.CheckAsync(InstallKind.Installer, TestContext.Current.CancellationToken);
        var path = Path.Combine(_directory, "setup.exe");
        var progress = new List<double>();

        await updater.DownloadAsync(update!.Asset!, path, new SynchronousProgress(progress.Add), TestContext.Current.CancellationToken);

        Assert.Equal(SetupBytes, File.ReadAllBytes(path));
        Assert.Equal(1.0, progress[^1]);
    }

    [Fact]
    public async Task Tampered_download_is_rejected_and_deleted()
    {
        var updater = Updater(Release("v0.2.0", setupDigest: "sha256:" + new string('0', 64)));
        var update = await updater.CheckAsync(InstallKind.Installer, TestContext.Current.CancellationToken);
        var path = Path.Combine(_directory, "setup.exe");

        await Assert.ThrowsAsync<UpdateVerificationException>(() =>
            updater.DownloadAsync(update!.Asset!, path, cancellationToken: TestContext.Current.CancellationToken));
        Assert.False(File.Exists(path));
    }

    [Fact]
    public async Task A_download_github_published_no_digest_for_is_refused()
    {
        var asset = new ReleaseAsset("unpublished", new Uri("https://github.com/download/unpublished"),
            new Uri("https://api.github.com/assets/unpublished"), SetupBytes.Length, Digest: null);
        var path = Path.Combine(_directory, "setup.exe");

        var refused = await Assert.ThrowsAsync<UpdateVerificationException>(() =>
            Updater(null).DownloadAsync(asset, path, cancellationToken: TestContext.Current.CancellationToken));

        Assert.Equal(VerificationFailure.NoDigest, refused.Failure);
        Assert.False(File.Exists(path));
    }

    [Fact]
    public async Task Missing_digest_is_fetched_from_the_asset()
    {
        var updater = Updater(Release("v0.2.0", setupDigest: null));
        var update = await updater.CheckAsync(InstallKind.Installer, TestContext.Current.CancellationToken);

        await updater.DownloadAsync(update!.Asset!, Path.Combine(_directory, "setup.exe"), cancellationToken: TestContext.Current.CancellationToken);
    }

    private static GitHubUpdater Updater(string? releaseJson) =>
        new(new HttpClient(new FakeGitHub(releaseJson)), new UpdaterOptions("owner/opensense", new Version(0, 1, 0)), NullLogger<GitHubUpdater>.Instance);

    private static GitHubAsset Asset(string name, string? digest) =>
        new(name, new Uri($"https://api.github.com/assets/{name}"), new Uri($"https://github.com/download/{name}"), SetupBytes.Length, digest);

    private static string Release(string tag, string? setupDigest = "published") => $$"""
        {
          "tag_name": "{{tag}}", "name": "OpenSense {{tag}}", "html_url": "https://github.com/owner/opensense/releases/tag/{{tag}}",
          "draft": false, "prerelease": false, "published_at": "2026-10-01T12:00:00Z",
          "assets": [
            { "name": "OpenSense-{{tag.TrimStart('v')}}-Setup-x64.exe", "url": "https://api.github.com/assets/setup",
              "browser_download_url": "https://github.com/download/setup", "size": {{SetupBytes.Length}},
              "digest": {{(setupDigest is null ? "null" : $"\"{(setupDigest == "published" ? SetupDigest : setupDigest)}\"")}} },
            { "name": "OpenSense-{{tag.TrimStart('v')}}-Portable-x64.zip", "url": "https://api.github.com/assets/zip",
              "browser_download_url": "https://github.com/download/zip", "size": 1, "digest": "sha256:00" }
          ]
        }
        """;

    /// <summary>Answers the URLs the updater uses (and an asset without a digest); 404 for a repository without releases.</summary>
    private sealed class FakeGitHub(string? releaseJson) : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            var url = request.RequestUri!.ToString();
            HttpResponseMessage response = url switch
            {
                _ when url.EndsWith("/releases/latest", StringComparison.Ordinal) && releaseJson is null => new(HttpStatusCode.NotFound),
                _ when url.EndsWith("/releases/latest", StringComparison.Ordinal) => Json(releaseJson!),
                "https://api.github.com/assets/setup" => Json($$"""{ "name": "setup", "url": "{{url}}", "browser_download_url": "https://github.com/download/setup", "size": 1, "digest": "{{SetupDigest}}" }"""),
                "https://github.com/download/setup" => new(HttpStatusCode.OK) { Content = new ByteArrayContent(SetupBytes) },
                "https://api.github.com/assets/unpublished" => Json($$"""{ "name": "unpublished", "url": "{{url}}", "browser_download_url": "https://github.com/download/unpublished", "size": 1 }"""),
                "https://github.com/download/unpublished" => new(HttpStatusCode.OK) { Content = new ByteArrayContent(SetupBytes) },
                _ => new(HttpStatusCode.NotFound),
            };
            return Task.FromResult(response);
        }

        private static HttpResponseMessage Json(string json) =>
            new(HttpStatusCode.OK) { Content = new StringContent(json, Encoding.UTF8, "application/json") };
    }

    /// <summary>Progress&lt;T&gt; posts to the thread pool; tests want reports in order, now.</summary>
    private sealed class SynchronousProgress(Action<double> report) : IProgress<double>
    {
        public void Report(double value) => report(value);
    }

    public void Dispose()
    {
        if (Directory.Exists(_directory))
            Directory.Delete(_directory, recursive: true);
    }
}

/// <summary>A portable copy updates itself by copying the new version's files over its own folder.</summary>
public sealed class PortableUpdateTests : IDisposable
{
    private readonly string _directory = Path.Combine(Path.GetTempPath(), "OpenSense.Tests", Guid.NewGuid().ToString("N"));

    public PortableUpdateTests()
    {
        Write(Installed, "OpenSense.exe", "old app");
        Write(Installed, "OpenSense.Core.dll", "old core");
        Write(Installed, @"logs\opensense.log", "the user's log");
        Write(Unpacked, "OpenSense.exe", "new app");
        Write(Unpacked, "OpenSense.Core.dll", "new core");
        Write(Unpacked, "OpenSense.Lighting.dll", "new lighting");
    }

    private string Installed => Path.Combine(_directory, "OpenSense");
    private string Unpacked => Path.Combine(_directory, "update");
    private string Backup => Path.Combine(_directory, "backup");

    [Fact]
    public void The_new_version_replaces_the_old_and_keeps_what_it_replaced()
    {
        Assert.Equal((Replaced: 2, Added: 1), PortableUpdate.CopyOver(Unpacked, Installed, Backup));

        Assert.Equal("new app", Read(Installed, "OpenSense.exe"));
        Assert.Equal("new lighting", Read(Installed, "OpenSense.Lighting.dll"));
        Assert.Equal("the user's log", Read(Installed, @"logs\opensense.log"));
        Assert.Equal("old core", Read(Backup, "OpenSense.Core.dll"));
    }

    [Fact]
    public void A_file_still_in_use_puts_the_old_version_back()
    {
        Write(Installed, "Zeta.dll", "old zeta");
        Write(Unpacked, "Zeta.dll", "new zeta"); // copied after the others
        using (File.Open(Path.Combine(Installed, "Zeta.dll"), FileMode.Open, FileAccess.Read, FileShare.Read))
            Assert.ThrowsAny<IOException>(() => PortableUpdate.CopyOver(Unpacked, Installed, Backup));

        Assert.Equal("old app", Read(Installed, "OpenSense.exe"));
        Assert.Equal("old core", Read(Installed, "OpenSense.Core.dll"));
        Assert.Equal("old zeta", Read(Installed, "Zeta.dll"));
        Assert.False(File.Exists(Path.Combine(Installed, "OpenSense.Lighting.dll")));
    }

    private static void Write(string folder, string file, string text)
    {
        var path = Path.Combine(folder, file);
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        File.WriteAllText(path, text);
    }

    private static string Read(string folder, string file) => File.ReadAllText(Path.Combine(folder, file));

    public void Dispose()
    {
        if (Directory.Exists(_directory))
            Directory.Delete(_directory, recursive: true);
    }
}

/// <summary>Conditional ETag checks and background release notification monitor.</summary>
public sealed class UpdateMonitorTests
{
    [Fact]
    public async Task Conditional_etag_check_returns_304_until_new_release_ships()
    {
        var handler = new ETagGitHub("\"etag-v0.2.0\"", ReleaseJson("v0.2.0"));
        var updater = new GitHubUpdater(new HttpClient(handler), new UpdaterOptions("owner/opensense", new Version(0, 1, 0)), NullLogger<GitHubUpdater>.Instance);

        var first = await updater.CheckWithETagAsync(InstallKind.Installer, etag: null, TestContext.Current.CancellationToken);
        Assert.False(first.NotModified);
        Assert.Equal("\"etag-v0.2.0\"", first.ETag);
        Assert.Equal("v0.2.0", first.Update!.Tag);

        var unchanged = await updater.CheckWithETagAsync(InstallKind.Installer, first.ETag, TestContext.Current.CancellationToken);
        Assert.True(unchanged.NotModified);
        Assert.Equal("\"etag-v0.2.0\"", unchanged.ETag);
        Assert.Null(unchanged.Update);
        Assert.Equal("\"etag-v0.2.0\"", handler.LastIfNoneMatch);

        // Simulate new CI/CD deployment publishing v0.3.0 with a fresh ETag.
        handler.Publish("\"etag-v0.3.0\"", ReleaseJson("v0.3.0"));
        var deployed = await updater.CheckWithETagAsync(InstallKind.Installer, unchanged.ETag, TestContext.Current.CancellationToken);
        Assert.False(deployed.NotModified);
        Assert.Equal("\"etag-v0.3.0\"", deployed.ETag);
        Assert.Equal("v0.3.0", deployed.Update!.Tag);
    }

    [Fact]
    public async Task Monitor_notifies_once_respects_declined_version_and_notifies_on_next_release()
    {
        var handler = new ETagGitHub("\"etag-1\"", ReleaseJson("v0.2.0"));
        var updater = new GitHubUpdater(new HttpClient(handler), new UpdaterOptions("owner/opensense", new Version(0, 1, 0)), NullLogger<GitHubUpdater>.Instance);
        string? declined = null;
        var notified = new List<string>();
        using var monitor = new UpdateMonitor(updater, InstallKind.Installer, () => declined, NullLogger<UpdateMonitor>.Instance);
        monitor.UpdateAvailable += u => notified.Add(u.Tag);

        // Initial check detects v0.2.0 once.
        Assert.Equal("v0.2.0", (await monitor.CheckOnceAsync(TestContext.Current.CancellationToken))?.Tag);
        // Subsequent 304 does not fire a duplicate notification.
        Assert.Equal("v0.2.0", (await monitor.CheckOnceAsync(TestContext.Current.CancellationToken))?.Tag);
        Assert.Equal(["v0.2.0"], notified);

        // User chooses "No, stay on current version".
        declined = "v0.2.0";
        monitor.ClearLatest();
        Assert.Null(await monitor.CheckOnceAsync(TestContext.Current.CancellationToken));
        Assert.Equal(["v0.2.0"], notified);

        // New CI/CD release v0.3.0 ships -> notifies again.
        handler.Publish("\"etag-2\"", ReleaseJson("v0.3.0"));
        Assert.Equal("v0.3.0", (await monitor.CheckOnceAsync(TestContext.Current.CancellationToken))?.Tag);
        Assert.Equal(["v0.2.0", "v0.3.0"], notified);
    }

    [Fact]
    public async Task Background_loop_runs_on_startup_and_poll_interval_with_fake_time()
    {
        var time = new FakeTimeProvider();
        var handler = new ETagGitHub("\"etag-0\"", ReleaseJson("v0.1.0")); // currently up to date
        var updater = new GitHubUpdater(new HttpClient(handler), new UpdaterOptions("owner/opensense", new Version(0, 1, 0)), NullLogger<GitHubUpdater>.Instance);
        var detected = new TaskCompletionSource<AvailableUpdate>(TaskCreationOptions.RunContinuationsAsynchronously);
        using var monitor = new UpdateMonitor(
            updater,
            InstallKind.Installer,
            () => null,
            NullLogger<UpdateMonitor>.Instance,
            timeProvider: time,
            initialDelay: TimeSpan.FromSeconds(5),
            pollInterval: UpdateMonitor.DefaultPollInterval);
        monitor.UpdateAvailable += u => detected.TrySetResult(u);

        using var cts = new CancellationTokenSource();
        var loop = monitor.RunAsync(cts.Token);

        // Advance past startup delay -> first check sees v0.1.0 (no update).
        time.Advance(TimeSpan.FromSeconds(5));
        await WaitUntilAsync(() => handler.RequestCount >= 1);
        Assert.False(detected.Task.IsCompleted);

        // Deploy v0.2.0 via CI/CD, advance past the 5-minute default poll interval -> monitor detects and notifies.
        handler.Publish("\"etag-2\"", ReleaseJson("v0.2.0"));
        Assert.Equal(TimeSpan.FromMinutes(5), UpdateMonitor.DefaultPollInterval);
        time.Advance(UpdateMonitor.DefaultPollInterval);
        var update = await detected.Task.WaitAsync(TimeSpan.FromSeconds(5), TestContext.Current.CancellationToken);
        Assert.Equal("v0.2.0", update.Tag);

        cts.Cancel();
        await loop;
    }

    [Fact]
    public async Task ForceCheck_bypasses_etag_and_declined_tag()
    {
        var handler = new ETagGitHub("\"etag-1\"", ReleaseJson("v0.2.0"));
        var updater = new GitHubUpdater(new HttpClient(handler), new UpdaterOptions("owner/opensense", new Version(0, 1, 0)), NullLogger<GitHubUpdater>.Instance);
        string? declined = "v0.2.0";
        using var monitor = new UpdateMonitor(updater, InstallKind.Installer, () => declined, NullLogger<UpdateMonitor>.Instance);

        // Background check respects declined tag and caches ETag.
        Assert.Null(await monitor.CheckOnceAsync(TestContext.Current.CancellationToken));
        Assert.Equal("\"etag-1\"", monitor.ETag);

        // Manual ForceCheck from Settings bypasses both ETag cache and declined tag.
        var found = await monitor.ForceCheckAsync(TestContext.Current.CancellationToken);
        Assert.NotNull(found);
        Assert.Equal("v0.2.0", found.Tag);
        Assert.Null(handler.LastIfNoneMatch);
        Assert.Equal("v0.2.0", monitor.Latest?.Tag);
    }

    [Fact]
    public async Task ForceCheck_surfaces_http_errors()
    {
        var handler = new ETagGitHub("\"etag-1\"", ReleaseJson("v0.2.0")) { FailWith = HttpStatusCode.ServiceUnavailable };
        var updater = new GitHubUpdater(new HttpClient(handler), new UpdaterOptions("owner/opensense", new Version(0, 1, 0)), NullLogger<GitHubUpdater>.Instance);
        using var monitor = new UpdateMonitor(updater, InstallKind.Installer, () => null, NullLogger<UpdateMonitor>.Instance);

        await Assert.ThrowsAsync<HttpRequestException>(() => monitor.ForceCheckAsync(TestContext.Current.CancellationToken));
    }

    [Fact]
    public async Task Dispose_during_inflight_checks_does_not_throw_ObjectDisposedException()
    {
        var entered = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var release = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var handler = new BlockingGitHub(entered, release, ReleaseJson("v0.2.0"));
        var updater = new GitHubUpdater(new HttpClient(handler), new UpdaterOptions("owner/opensense", new Version(0, 1, 0)), NullLogger<GitHubUpdater>.Instance);
        var monitor = new UpdateMonitor(updater, InstallKind.Installer, () => null, NullLogger<UpdateMonitor>.Instance);

        var inflight = monitor.ForceCheckAsync(TestContext.Current.CancellationToken);
        await entered.Task.WaitAsync(TimeSpan.FromSeconds(5), TestContext.Current.CancellationToken);

        // Dispose while the HTTP request is still in flight; finishing the request must not throw ObjectDisposedException.
        monitor.Dispose();
        release.SetResult();

        Assert.Null(await inflight);
        Assert.Null(await monitor.CheckOnceAsync(TestContext.Current.CancellationToken));
    }

    private static async Task WaitUntilAsync(Func<bool> condition)
    {
        for (var i = 0; i < 100 && !condition(); i++)
            await Task.Delay(10);
    }

    private static string ReleaseJson(string tag) => $$"""
        {
          "tag_name": "{{tag}}", "name": "OpenSense {{tag}}", "html_url": "https://github.com/owner/opensense/releases/tag/{{tag}}",
          "draft": false, "prerelease": false, "published_at": "2026-12-03T12:00:00Z",
          "assets": [
            { "name": "OpenSense-{{tag.TrimStart('v')}}-Setup-x64.exe", "url": "https://api.github.com/assets/setup",
              "browser_download_url": "https://github.com/download/setup", "size": 100, "digest": "sha256:00" }
          ]
        }
        """;

    private sealed class ETagGitHub(string etag, string releaseJson) : HttpMessageHandler
    {
        private string _etag = etag;
        private string _json = releaseJson;

        public int RequestCount { get; private set; }

        public string? LastIfNoneMatch { get; private set; }

        public HttpStatusCode? FailWith { get; set; }

        public void Publish(string newETag, string newJson)
        {
            _etag = newETag;
            _json = newJson;
        }

        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            RequestCount++;
            LastIfNoneMatch = request.Headers.IfNoneMatch.FirstOrDefault()?.Tag;
            if (FailWith is { } status)
                return Task.FromResult(new HttpResponseMessage(status));
            if (string.Equals(LastIfNoneMatch, _etag, StringComparison.Ordinal))
                return Task.FromResult(new HttpResponseMessage(HttpStatusCode.NotModified));

            var response = new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = new StringContent(_json, Encoding.UTF8, "application/json"),
            };
            response.Headers.ETag = new EntityTagHeaderValue(_etag);
            return Task.FromResult(response);
        }
    }

    private sealed class BlockingGitHub(TaskCompletionSource entered, TaskCompletionSource release, string releaseJson) : HttpMessageHandler
    {
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            entered.TrySetResult();
            await release.Task.WaitAsync(cancellationToken);
            return new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = new StringContent(releaseJson, Encoding.UTF8, "application/json"),
            };
        }
    }
}
