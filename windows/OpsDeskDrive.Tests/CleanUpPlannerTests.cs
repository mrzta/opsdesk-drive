using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class CleanUpPlannerTests
{
    private static CleanUpFile File(string id, string name, string folder, ulong size) =>
        new(id, name, folder, size, 1);

    [Fact]
    public void LargestFiles_OrdersBySizeAndHonoursLimit()
    {
        var files = new[]
        {
            File("1", "small.txt", "My Drive", 10),
            File("2", "big.bin", "My Drive / Work", 500),
            File("3", "middle.jpg", "My Drive / Photos", 100),
        };

        var largest = CleanUpPlanner.LargestFiles(files, 2);

        Assert.Equal(new[] { "2", "3" }, largest.Select(file => file.NodeId));
    }

    [Fact]
    public void FindDuplicates_GroupsSameNameAndSizeIgnoringCase()
    {
        var files = new[]
        {
            File("1", "Report.pdf", "My Drive / Work", 100),
            File("2", "report.pdf", "My Drive / Home", 100),
            File("3", "Report.pdf", "My Drive / Bold", 200),
            File("4", "Other.pdf", "My Drive / Home", 100),
            File("5", "Single.pdf", "My Drive", 100),
        };

        var groups = CleanUpPlanner.FindDuplicates(files);

        var group = Assert.Single(groups);
        Assert.Equal(100UL, group.SizeBytes);
        Assert.Equal(new[] { "2", "1" }, group.Files.Select(file => file.NodeId));
    }

    [Fact]
    public void FindDuplicates_OrdersBiggerPotentialSavingsFirst()
    {
        var files = new[]
        {
            File("1", "a.txt", "My Drive / One", 10),
            File("2", "a.txt", "My Drive / Two", 10),
            File("3", "b.bin", "My Drive / One", 500),
            File("4", "b.bin", "My Drive / Two", 500),
            File("5", "b.bin", "My Drive / Three", 500),
        };

        var groups = CleanUpPlanner.FindDuplicates(files);

        Assert.Equal(new[] { "b.bin", "a.txt" }, groups.Select(group => group.Name));
    }

    [Fact]
    public void FindDuplicates_ReturnsEmptyWhenNamesOrSizesDiffer()
    {
        var files = new[]
        {
            File("1", "Report.pdf", "My Drive / Work", 100),
            File("2", "Report.pdf", "My Drive / Home", 101),
            File("3", "Summary.pdf", "My Drive / Home", 100),
        };

        Assert.Empty(CleanUpPlanner.FindDuplicates(files));
    }
}
