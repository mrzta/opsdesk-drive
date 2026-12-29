using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class ThumbnailRulesTests
{
    [Theory]
    [InlineData("Garden.jpg", "")]
    [InlineData("photo.JPEG", "")]
    [InlineData("scan.png", "")]
    [InlineData("anim.gif", "")]
    [InlineData("shot.webp", "")]
    [InlineData("icon.bmp", "")]
    [InlineData("unknown.bin", "image/png; charset=binary")]
    public void CanThumbnail_AllowsSupportedPictures(string name, string mimeType)
    {
        Assert.True(ThumbnailRules.CanThumbnail(false, name, mimeType, 1024));
    }

    [Fact]
    public void CanThumbnail_AllowsExactlyTheSizeLimitAndRejectsOneByteMore()
    {
        Assert.True(ThumbnailRules.CanThumbnail(
            false, "limit.jpg", "", ThumbnailRules.MaxBytes));
        Assert.False(ThumbnailRules.CanThumbnail(
            false, "large.jpg", "", ThumbnailRules.MaxBytes + 1));
    }

    [Theory]
    [InlineData(true, "folder.jpg", "", 1024UL)]
    [InlineData(false, "vector.svg", "image/svg+xml", 1024UL)]
    [InlineData(false, "photo.heic", "image/heic", 1024UL)]
    [InlineData(false, "notes.txt", "text/plain", 1024UL)]
    [InlineData(false, "empty.png", "image/png", 0UL)]
    public void CanThumbnail_RejectsFoldersUnsupportedFormatsAndEmptyFiles(
        bool isDir,
        string name,
        string mimeType,
        ulong sizeBytes)
    {
        Assert.False(ThumbnailRules.CanThumbnail(isDir, name, mimeType, sizeBytes));
    }
}
