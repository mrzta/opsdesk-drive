using System.ComponentModel;
using System.Runtime.CompilerServices;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Media;
using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;

namespace OpsDeskDrive.Views;

/// <summary>Something on the Photos page that shows a small picture once it is there.</summary>
public abstract class WithPicture : INotifyPropertyChanged
{
    private ImageSource? _picture;

    public event PropertyChangedEventHandler? PropertyChanged;

    public ImageSource? Picture
    {
        get => _picture;
        private set
        {
            if (!ReferenceEquals(_picture, value))
            {
                _picture = value;
                Tell();
            }
        }
    }

    /// <summary>Whether it is on screen, or about to be.</summary>
    internal bool Wanted { get; private set; }

    internal async void Show(PhotoPreviews previews, NodeSummary photo)
    {
        Wanted = true;
        if (Picture is not null)
        {
            return;
        }
        var picture = previews.Ready(photo) ?? await previews.GetAsync(photo, () => Wanted);
        if (Wanted && picture is not null)
        {
            Picture = picture;
        }
    }

    /// <summary>Thousands of pictures would not fit into the memory.</summary>
    internal void Rest()
    {
        Wanted = false;
        Picture = null;
    }

    protected void Tell([CallerMemberName] string? name = null) => PropertyChanged?.Invoke(this, new(name));
}

public sealed class PhotoTile : WithPicture
{
    internal PhotoTile(NodeSummary photo) => Photo = photo;

    internal NodeSummary Photo { get; private set; }

    public string Name => Photo.Name;

    public string Glyph => PhotoTimeline.IsVideo(Photo) ? "\uE714" : "\uE91B";

    public Visibility VideoVisibility => PhotoTimeline.IsVideo(Photo) ? Visibility.Visible : Visibility.Collapsed;

    public Visibility StarVisibility => Photo.Starred ? Visibility.Visible : Visibility.Collapsed;

    /// <summary>With a star, a name or albums that changed. The picture stays.</summary>
    internal void Update(NodeSummary photo)
    {
        Photo = photo;
        Tell(nameof(Name));
        Tell(nameof(StarVisibility));
    }
}

/// <summary>The photos of a day, or of a month while they are shown small.</summary>
public sealed class PhotoGroup : List<PhotoTile>
{
    internal PhotoGroup(DateOnly date, string? month, string? day, IEnumerable<PhotoTile> tiles)
        : base(tiles)
    {
        Date = date;
        Month = month ?? string.Empty;
        Day = day ?? string.Empty;
    }

    internal DateOnly Date { get; }

    public string Month { get; }

    public Visibility MonthVisibility => Month.Length > 0 ? Visibility.Visible : Visibility.Collapsed;

    public string Day { get; }

    public Visibility DayVisibility => Day.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
}

/// <summary>An album or a memory.</summary>
public sealed class PhotoCard : WithPicture
{
    internal PhotoCard(string title, string detail, NodeSummary cover, IReadOnlyList<NodeSummary> photos, PhotoAlbum? album = null)
    {
        Title = title;
        Detail = detail;
        Cover = cover;
        Photos = photos;
        Album = album;
    }

    public string Title { get; }

    public string Detail { get; }

    internal NodeSummary Cover { get; }

    internal IReadOnlyList<NodeSummary> Photos { get; private set; }

    internal PhotoAlbum? Album { get; private set; }

    /// <summary>The same album with other details of its photos.</summary>
    internal void Take(PhotoAlbum album)
    {
        Album = album;
        Photos = album.Photos;
    }
}

public sealed class CardGroup : List<PhotoCard>
{
    internal CardGroup(string title, IEnumerable<PhotoCard> cards)
        : base(cards) => Title = title;

    public string Title { get; }
}
