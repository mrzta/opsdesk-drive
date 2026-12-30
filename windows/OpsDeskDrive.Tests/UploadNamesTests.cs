using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class UploadNamesTests
{
    [Fact]
    public void FilesOfOneNameDoNotReplaceEachOther()
    {
        Assert.Equal(
            ["invoice.pdf", "Invoice (3).pdf", "notes", "notes (2)", "invoice (4).pdf"],
            UploadNames.Distinct(
                ["invoice.pdf", "Invoice.pdf", "notes", "notes", "invoice.pdf"],
                ["invoice.pdf", "INVOICE (2).pdf"]));
    }

    [Fact]
    public void AFreeNameThatAnotherFileHasIsNotUsedTwice()
    {
        Assert.Equal(
            ["a.txt", "a (2).txt", "a (2) (2).txt"],
            UploadNames.Distinct(["a.txt", "a.txt", "a (2).txt"], []));
    }
}
