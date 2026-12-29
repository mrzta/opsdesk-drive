using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class FolderDownloadServiceTests
{
    [Theory]
    [InlineData("report.pdf", "report.pdf")]
    [InlineData("a/b\\c:d.txt", "a_b_c_d.txt")]
    [InlineData("what?*<>|\".txt", "what______.txt")]
    [InlineData("tab\there", "tab_here")]
    [InlineData("..", "_")]
    [InlineData("../../x", ".._.._x")]
    [InlineData("", "_")]
    [InlineData(".hidden", ".hidden")]
    [InlineData("trailing. ", "trailing")]
    [InlineData("con", "_con")]
    [InlineData("CON .txt", "_CON .txt")]
    [InlineData("CONOUT$", "_CONOUT$")]
    [InlineData("NUL.txt", "_NUL.txt")]
    [InlineData("nul.tar.gz", "_nul.tar.gz")]
    [InlineData("COM1", "_COM1")]
    [InlineData("lpt0.log", "_lpt0.log")]
    [InlineData("COM\u00b9", "_COM\u00b9")]
    [InlineData("COM\u00e9", "COM\u00e9")]
    [InlineData("comet.txt", "comet.txt")]
    [InlineData("d\u00eda \u20ac.txt", "d\u00eda \u20ac.txt")]
    public void SafeName_MakesWindowsSafeNames(string raw, string expected)
    {
        Assert.Equal(expected, FolderDownloadService.SafeName(raw));
    }

    [Fact]
    public void SafeName_ShortensLongNamesAndKeepsTheExtension()
    {
        var longName = FolderDownloadService.SafeName(
            string.Concat(Enumerable.Repeat("\u00e9\U0001f600", 400)) + ".docx");

        Assert.True(longName.Length <= FolderDownloadService.MaxNameLength);
        Assert.EndsWith(".docx", longName);
    }

    [Fact]
    public void FreeName_NumbersDuplicates()
    {
        var taken = new HashSet<string>(StringComparer.Ordinal)
        {
            FolderDownloadService.Fold("a.txt"),
            FolderDownloadService.Fold("a (2).txt"),
        };

        Assert.Equal("A (3).txt", FolderDownloadService.FreeName("A.txt", taken));
        Assert.Equal("b", FolderDownloadService.FreeName("b", taken));
    }

    [Theory]
    [InlineData("Report.TXT", "report.txt", "report (2).txt")]
    [InlineData("\u039f\u0394\u039f\u03a3", "\u03bf\u03b4\u03bf\u03c2", "\u03bf\u03b4\u03bf\u03c2 (2)")]
    [InlineData("\u03bf\u03b4\u03bf\u03c3", "\u03bf\u03b4\u03bf\u03c2", "\u03bf\u03b4\u03bf\u03c2 (2)")]
    [InlineData("a_b", "a:b", "a_b (2)")]
    public void FreeName_ComparesNamesTheWayWindowsDoes(string there, string incoming, string expected)
    {
        var taken = new HashSet<string>(StringComparer.Ordinal)
        {
            FolderDownloadService.Fold(there),
        };

        Assert.Equal(expected, FolderDownloadService.FreeName(incoming, taken));
    }

    [Fact]
    public void FreeName_LeavesComposedCasesThatWindowsKeepsApart()
    {
        var taken = new HashSet<string>(StringComparer.Ordinal)
        {
            FolderDownloadService.Fold("strasse"),
        };

        Assert.Equal("stra\u00dfe", FolderDownloadService.FreeName("stra\u00dfe", taken));
    }

    [Fact]
    public void BuildPlan_BuildsTheFolderTreeAndSortsFoldersFirst()
    {
        var all = new[]
        {
            new DownloadNode("f1", null, "Notes.txt", false, 10),
            new DownloadNode("d1", null, "Work", true),
            new DownloadNode("f2", "d1", "Plan.txt", false, 20),
            new DownloadNode("e1", "missing", "Orphan.txt", false, 30),
        };
        var selected = new[] { all[0], all[1] };

        var plan = FolderDownloadService.BuildPlan(all, selected);

        Assert.Equal(2, plan.Count);
        Assert.Equal("Work", plan[0].Node.Name);
        Assert.Equal("Notes.txt", plan[1].Node.Name);
        Assert.Single(plan[0].Children);
        var child = plan[0].Children[0];
        Assert.Equal("Plan.txt", child.Node.Name);
        Assert.Equal(1, FolderDownloadService.CountFolders(plan));
        Assert.Equal(2, FolderDownloadService.CountFiles(plan));
        Assert.Equal(30UL, FolderDownloadService.CountBytes(plan));
    }

    [Fact]
    public async Task Download_KeepsExistingFilesAndUsesSafeNames()
    {
        var root = CreateTempFolder();
        try
        {
            await File.WriteAllTextAsync(Path.Combine(root, "report.txt"), "old");
            await File.WriteAllTextAsync(Path.Combine(root, "notes.txt.tmp"), "old temp");
            Directory.CreateDirectory(Path.Combine(root, "Photos"));

            var all = new List<DownloadNode>
            {
                new("f1", null, "report.txt", false, 3),
                new("f2", null, "notes.txt", false, 3),
                new("f3", null, "..", false, 1),
                new("d1", null, "Photos", true),
                new("f4", "d1", "CON", false, 1),
            };
            var selected = all.Where(node => node.ParentId is null).ToList();
            var plan = FolderDownloadService.BuildPlan(all, selected);
            var saved = new List<string>();
            async Task Download(string id, string destination)
            {
                saved.Add(destination);
                await File.WriteAllTextAsync(destination, "new-" + id);
            }

            var result = await FolderDownloadService.DownloadAsync(plan, root, Download);

            Assert.False(result.Cancelled);
            Assert.False(result.SessionExpired);
            Assert.Empty(result.Failures);
            Assert.Equal(4, result.FilesDownloaded);
            Assert.Equal(1, result.FoldersCreated);
            Assert.Equal("old", await File.ReadAllTextAsync(Path.Combine(root, "report.txt")));
            Assert.Equal("new-f1", await File.ReadAllTextAsync(Path.Combine(root, "report (2).txt")));
            Assert.Equal("old temp", await File.ReadAllTextAsync(Path.Combine(root, "notes.txt.tmp")));
            Assert.False(File.Exists(Path.Combine(root, "notes.txt")));
            Assert.Equal("new-f2", await File.ReadAllTextAsync(Path.Combine(root, "notes (2).txt")));
            Assert.Equal("new-f3", await File.ReadAllTextAsync(Path.Combine(root, "_")));
            Assert.Equal("new-f4", await File.ReadAllTextAsync(Path.Combine(root, "Photos (2)", "_CON")));
            Assert.All(saved, path =>
                Assert.True(
                    Path.GetFullPath(path).StartsWith(
                        Path.GetFullPath(root) + Path.DirectorySeparatorChar,
                        StringComparison.OrdinalIgnoreCase)));
        }
        finally
        {
            Directory.Delete(root, recursive: true);
        }
    }

    [Fact]
    public async Task Download_ContinuesPastFailuresAndListsThem()
    {
        var root = CreateTempFolder();
        try
        {
            var all = new[]
            {
                new DownloadNode("ok", null, "ok.txt", false, 2),
                new DownloadNode("bad", null, "bad.txt", false, 2),
                new DownloadNode("last", null, "last.txt", false, 2),
            };
            var plan = FolderDownloadService.BuildPlan(all, all);
            async Task Download(string id, string destination)
            {
                if (id == "bad")
                {
                    throw new IOException("disk full");
                }
                await File.WriteAllTextAsync(destination, "saved");
            }

            var result = await FolderDownloadService.DownloadAsync(
                plan,
                root,
                Download,
                describeError: ex => "Could not save: " + ex.Message);

            Assert.Equal(2, result.FilesDownloaded);
            Assert.Single(result.Failures);
            var failure = result.Failures[0];
            Assert.Equal("bad.txt", failure.RelativePath);
            Assert.Equal("Could not save: disk full", failure.Reason);
            Assert.True(File.Exists(Path.Combine(root, "ok.txt")));
            Assert.True(File.Exists(Path.Combine(root, "last.txt")));
            Assert.False(File.Exists(Path.Combine(root, "bad.txt")));
        }
        finally
        {
            Directory.Delete(root, recursive: true);
        }
    }

    [Fact]
    public async Task Download_StopsBetweenFilesWhenCancelled()
    {
        var root = CreateTempFolder();
        try
        {
            var all = new[]
            {
                new DownloadNode("f1", null, "one.txt", false, 1),
                new DownloadNode("f2", null, "two.txt", false, 1),
            };
            var plan = FolderDownloadService.BuildPlan(all, all);
            using var cancellation = new CancellationTokenSource();
            cancellation.Cancel();
            var calls = 0;
            Task Download(string id, string destination)
            {
                calls++;
                return File.WriteAllTextAsync(destination, "saved");
            }

            var result = await FolderDownloadService.DownloadAsync(
                plan,
                root,
                Download,
                cancellationToken: cancellation.Token);

            Assert.True(result.Cancelled);
            Assert.Equal(0, result.FilesDownloaded);
            Assert.Equal(0, calls);
            Assert.Empty(result.Failures);
        }
        finally
        {
            Directory.Delete(root, recursive: true);
        }
    }

    [Fact]
    public async Task Download_StopsWhenTheSessionEnds()
    {
        var root = CreateTempFolder();
        try
        {
            var all = new[]
            {
                new DownloadNode("f1", null, "one.txt", false, 1),
                new DownloadNode("f2", null, "two.txt", false, 1),
            };
            var plan = FolderDownloadService.BuildPlan(all, all);
            var expired = new InvalidOperationException("expired");
            var calls = 0;
            Task Download(string id, string destination)
            {
                calls++;
                throw expired;
            }

            var result = await FolderDownloadService.DownloadAsync(
                plan,
                root,
                Download,
                describeError: _ => "Session ended",
                isUnauthorized: ex => ReferenceEquals(ex, expired));

            Assert.True(result.SessionExpired);
            Assert.Equal(1, calls);
            Assert.Equal(0, result.FilesDownloaded);
            Assert.Single(result.Failures);
            var failure = result.Failures[0];
            Assert.Equal("one.txt", failure.RelativePath);
        }
        finally
        {
            Directory.Delete(root, recursive: true);
        }
    }

    private static string CreateTempFolder()
    {
        var path = Path.Combine(
            Path.GetTempPath(),
            "opsdesk-download-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(path);
        return path;
    }
}
