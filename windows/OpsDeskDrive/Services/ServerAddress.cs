namespace OpsDeskDrive.Services;

public static class ServerAddress
{
    /// <summary>The address as typed, with https:// in front when the person left it out.</summary>
    public static string Complete(string? typed)
    {
        var address = (typed ?? string.Empty).Trim();
        return address.Length == 0 || address.Contains("://", StringComparison.Ordinal)
            ? address
            : $"https://{address}";
    }

    /// <summary>The address without the certificate that may be kept behind it.</summary>
    public static string Shown(string? address) => (address ?? string.Empty).Split('#')[0];

    /// <summary>The typed address, with the certificate that is trusted for exactly this one.</summary>
    public static string WithTrust(string? typed, string? trusted)
    {
        var address = Complete(typed).TrimEnd('/');
        return trusted is not null && Shown(trusted) == address ? trusted : address;
    }
}
