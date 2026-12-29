using System.Globalization;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public sealed class PhotoTimelineTests
{
    private static readonly DateOnly Today = new(2026, 12, 29);

    private static long At(int year, int month, int day, int hour = 12) =>
        new DateTimeOffset(year, month, day, hour, 0, 0, TimeSpan.Zero).ToUnixTimeSeconds();

    private static NodeSummary Photo(
        string name, long? dated, long? added = null, string type = "image/jpeg", bool starred = false, params string[] albums) =>
        new(name, null, false, name, "/" + name, 1, type, 1, 0, added ?? At(2026, 12, 20), dated, dated, starred, albums, name);

    [Fact]
    public void Photos_come_by_day_and_then_by_time()
    {
        var days = PhotoTimeline.Days(
            [Photo("old", At(2020, 5, 1)), Photo("noon", At(2026, 12, 29)), Photo("evening", At(2026, 12, 29, 20))], Today);
        Assert.Equal([Today, new DateOnly(2020, 5, 1)], days.Select(day => day.Date));
        Assert.Equal(["evening", "noon"], days[0].Photos.Select(photo => photo.Name));
    }

    [Fact]
    public void Without_a_date_or_with_a_wrong_clock_the_day_it_was_added_counts()
    {
        Assert.Equal(new DateOnly(2026, 12, 20), PhotoTimeline.DayOf(Photo("a", null), Today));
        Assert.Equal(new DateOnly(2026, 12, 20), PhotoTimeline.DayOf(Photo("a", At(2071, 1, 1)), Today));
        // Nonsense in a file must not end the app.
        Assert.Equal(new DateOnly(2026, 12, 20), PhotoTimeline.DayOf(Photo("a", long.MaxValue), Today));
        Assert.Equal(new DateOnly(2026, 12, 20), PhotoTimeline.DayOf(Photo("a", long.MinValue), Today));
        // Of its day, it comes last.
        var day = Assert.Single(PhotoTimeline.Days([Photo("undated", null), Photo("dated", At(2026, 12, 20, 1))], Today));
        Assert.Equal(["dated", "undated"], day.Photos.Select(photo => photo.Name));
    }

    [Fact]
    public void Memories_are_of_the_same_day_in_earlier_years()
    {
        var days = PhotoTimeline.Days(
        [
            Photo("today", At(2026, 12, 29)), Photo("last", At(2025, 12, 29)), Photo("five", At(2021, 12, 29)),
            Photo("other day", At(2025, 12, 28)), Photo("only added then", null, At(2024, 12, 29)),
        ], Today);
        var memories = PhotoTimeline.Memories(days, Today);
        Assert.Equal(["1 year ago", "5 years ago"], memories.Select(memory => memory.Title));
        Assert.Equal("last", Assert.Single(memories[0].Photos).Name);
    }

    [Fact]
    public void Albums_are_found_or_made()
    {
        var days = PhotoTimeline.Days(
        [
            Photo("Screenshot_1.png", 1, albums: "zoo"), Photo("IMG-20260301-WA0007.jpg", 2, starred: true),
            Photo("clip.mp4", 3, type: "video/mp4", albums: ["Family", "zoo"]), Photo("a.jpg", 4),
        ], Today);
        var albums = PhotoTimeline.Albums(days);
        Assert.Equal(
            ["Starred", "Videos", "Screenshots", "WhatsApp", "Family", "zoo"], albums.Select(album => album.Name));
        Assert.Equal([false, false, false, false, true, true], albums.Select(album => album.Own));
        Assert.Equal(2, albums[^1].Photos.Count);
        Assert.Equal("Screenshot_1.png", albums[^1].Cover.Name);
        Assert.Equal("clip.mp4", albums[1].Cover.Name);
        Assert.True(PhotoTimeline.Matches(days[0].Photos[1], "FAMI"));
        Assert.False(PhotoTimeline.Matches(days[0].Photos[0], "family"));
    }

    [Fact]
    public void Folders_and_other_files_are_no_photos()
    {
        Assert.False(PhotoTimeline.Belongs(Photo("a.pdf", null, type: "application/pdf")));
        Assert.False(PhotoTimeline.Belongs(Photo("a", null) with { IsDir = true }));
        Assert.True(PhotoTimeline.Belongs(Photo("a", null, type: "video/mp4")));
    }

    [Fact]
    public void Titles_and_settings_read_well()
    {
        CultureInfo.CurrentCulture = CultureInfo.GetCultureInfo("en-GB");
        Assert.Equal("Today", PhotoTimeline.DayTitle(Today, Today));
        Assert.Equal("Yesterday", PhotoTimeline.DayTitle(Today.AddDays(-1), Today));
        Assert.Equal("Sun, 27 Dec", PhotoTimeline.DayTitle(new(2026, 12, 27), Today));
        Assert.Equal("Mon, 6 Nov 2023", PhotoTimeline.DayTitle(new(2023, 11, 6), Today));
        Assert.Equal("December", PhotoTimeline.MonthTitle(Today, Today));
        Assert.Equal("August 2023", PhotoTimeline.MonthTitle(new(2023, 8, 1), Today));
        Assert.Equal(
            "ƒ/1.8 · 1/240 s · 5.4 mm · ISO 200",
            PhotoTimeline.Settings(new(null, null, 1.0 / 240, 1.8, 200, 5.4, null, null)));
        Assert.Equal("2.5 s", PhotoTimeline.Settings(new(null, null, 2.5, null, null, null, null, null)));
        Assert.Equal("", PhotoTimeline.Settings(new(null, null, 0, null, null, null, null, null)));
    }
}
