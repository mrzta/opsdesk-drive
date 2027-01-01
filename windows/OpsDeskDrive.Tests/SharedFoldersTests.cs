using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public sealed class SharedFoldersTests
{
    private static readonly string Code = $"folder.{new string('0', 32)}.{new string('A', 43)}";

    [Fact]
    public void ReadsALinkAndNothingElse()
    {
        Assert.Equal(("drive.example.com:8443", Code), SharedFolders.Read($"  https://drive.example.com:8443/shared#{Code}\n"));
        Assert.Null(SharedFolders.Read(null));
        Assert.Null(SharedFolders.Read(Code));
        Assert.Null(SharedFolders.Read($"https://drive.example.com/shared#{Code}A"));
        Assert.Null(SharedFolders.Read($"https://drive.example.com/join#{Code}"));
        Assert.Null(SharedFolders.Read($"https://me@evil.example/shared#{Code}"));
    }

    [Theory]
    [InlineData("drive.example.com", "https://drive.example.com", true)]
    [InlineData("Drive.Example.com:443", "https://drive.example.com/", true)]
    [InlineData("drive.example.com:8443", "https://drive.example.com", false)]
    [InlineData("evil.example", "https://drive.example.com", false)]
    [InlineData("drive.example.com", "", false)]
    public void KnowsWhetherItIsForThisServer(string server, string url, bool expected) =>
        Assert.Equal(expected, SharedFolders.IsFor(server, url));

    [Fact]
    public void SaysWhatSharingAFolderDoesToIt()
    {
        var text = SharedFolders.WhatSharingDoes("Trip");
        Assert.StartsWith("\"Trip\" moves to Shared folders", text);
        Assert.Contains("Links to anything in it stop working", text);
        Assert.Contains("goes to the trash", text);
    }

    [Fact]
    public void SaysWhatSomebodyCanDo()
    {
        Assert.StartsWith("Yours · only you · ", SharedFolders.Describe(new SharedFolder("1", "a", FolderRole.Owner, 1, 0, 0, null)));
        Assert.StartsWith("You can look and download · 3 people · ", SharedFolders.Describe(new SharedFolder("1", "a", FolderRole.Viewer, 3, 5, 0, null)));
        Assert.True(SharedFolders.MayChange(FolderRole.Editor));
        Assert.False(SharedFolders.MayChange(FolderRole.Viewer));
        Assert.Equal("ben (you)", SharedFolders.NameOf(new FolderMember("1", "ben", FolderRole.Editor, 0, true, null)));
    }
}
