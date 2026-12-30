namespace OpsDeskDrive.Services;

/// <param name="IsKnown">False if the server could not be asked, or shows an older copy.</param>
internal sealed record BeforeSignOut(bool IsKnown, int OnlyHere, string[] Names);

/// <param name="InBin">Items in the Recycle Bin that could not be removed.</param>
internal sealed record LeftOnThisPc(string[] Files, int InBin)
{
    public bool IsNothing => Files.Length == 0 && InBin == 0;
}

/// <summary>What signing out has to say before and after it removes the drive from this PC.</summary>
internal static class SignOutText
{
    public static (string Title, string Text) Warning(BeforeSignOut before)
    {
        if (!before.IsKnown)
        {
            return (
                "Your files can't be checked",
                "Your server can't be reached, or it shows an older copy of your drive. So nobody can tell whether " +
                "everything on this PC is safe there. If the server is broken, this PC may have the last copies.\n\n" +
                "Signing out deletes them from this PC.");
        }
        return (
            before.OnlyHere == 1 ? "1 file is not in your drive yet" : $"{before.OnlyHere:N0} files are not in your drive yet",
            $"{Names(before.Names, before.OnlyHere)}\n\n" +
            (before.OnlyHere == 1 ? "Signing out deletes it for good." : "Signing out deletes them for good.") +
            " Cancel, and OpsDesk Drive goes on storing what it can.");
    }

    public static string Left(LeftOnThisPc left) => string.Join("\n\n", new[]
    {
        left.Files.Length == 0 ? string.Empty
            : (left.Files.Length == 1 ? "1 file is" : $"{left.Files.Length:N0} files are") +
              " still in the OpsDesk Drive folder on this PC, as it was changed or in use just now: " +
              Names(left.Files.Take(5).ToArray(), left.Files.Length),
        left.InBin == 0 ? string.Empty
            : "Something of your drive is still in the Recycle Bin. Empty it to remove that too.",
    }.Where(part => part.Length > 0));

    private static string Names(IReadOnlyCollection<string> some, int all) =>
        string.Join(", ", some) + (all > some.Count ? $" and {all - some.Count:N0} more" : string.Empty);
}
