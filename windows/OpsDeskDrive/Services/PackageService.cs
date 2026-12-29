using System.Runtime.InteropServices;

namespace OpsDeskDrive.Services;

/// <summary>Tells the Microsoft Store version from the one installed from GitHub.</summary>
public static class PackageService
{
    private const int AppModelErrorNoPackage = 15700;

    /// <summary>The Store installs updates itself, so this version must not.</summary>
    public static bool IsStoreVersion { get; } = HasPackage();

    private static bool HasPackage()
    {
        var length = 0;
        return GetCurrentPackageFullName(ref length, IntPtr.Zero) != AppModelErrorNoPackage;
    }

    /// <summary>Where to look for this app's files, which for the Store version Windows moves elsewhere.</summary>
    public static string DataDir { get; } =
        Path.Combine(FindPrivateLocalAppData() ?? Local, "OpsDeskDrive");

    private static string Local => Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData);

    private static string? FindPrivateLocalAppData()
    {
        // The name has at most 64 characters.
        var name = new char[128];
        var length = name.Length;
        if (GetCurrentPackageFamilyName(ref length, name) != 0)
        {
            return null;
        }
        return Path.Combine(
            Local,
            "Packages",
            new string(name, 0, length - 1),
            "LocalCache",
            "Local");
    }

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetCurrentPackageFamilyName(ref int length, [Out] char[] name);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern int GetCurrentPackageFullName(ref int length, IntPtr name);
}
