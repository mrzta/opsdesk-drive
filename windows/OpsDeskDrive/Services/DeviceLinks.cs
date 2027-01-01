using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>What a new device has once another one said yes.</summary>
public sealed record LinkedSignIn(string SessionToken, string KekBase64, string Username);

/// <summary>This PC, while it waits for a yes.</summary>
public interface IDeviceLinkWait : IDisposable
{
    /// <summary>For the code. Only the app can read it.</summary>
    string Text { get; }

    string Digits { get; }

    TimeSpan GoodFor { get; }

    /// <summary>Null while nobody has said anything.</summary>
    Task<LinkedSignIn?> CollectAsync();

    /// <summary>This PC does not want the account after all. Never fails.</summary>
    Task TurnDownAsync();
}

/// <summary>This PC, while it lets another device in.</summary>
public interface IDeviceLinkOffer
{
    /// <summary>The text for the code.</summary>
    Task<(string Text, TimeSpan GoodFor)> StartAsync();

    /// <summary>Null while no device has scanned it.</summary>
    Task<string?> DigitsAsync();

    /// <summary>The server checks the password, as whoever gets in sees everything.</summary>
    Task ApproveAsync(string digits, string password);

    /// <summary>False if the server did not hear it, or if the device is in already. Never fails.</summary>
    Task<bool> RefuseAsync();
}

/// <summary>What can go wrong with a code.</summary>
public static class DeviceLinkProblem
{
    public static string Describe(Exception problem) => problem switch
    {
        DriveException.NotFound or DriveException.Integrity or DriveException.Crypto =>
            "This code does not work any more. Start again with a new one.",
        _ => ErrorText.FormatError(problem),
    };

    /// <summary>Nothing more comes of the code. 409 means that somebody else has answered it.</summary>
    public static bool IsOver(Exception problem) =>
        problem is DriveException.NotFound or DriveException.Integrity or DriveException.Crypto
            or DriveException.Server { status: 409 };

    /// <summary>Asking again may help: the connection is gone for a moment, or the server starts again.</summary>
    public static bool MayPass(Exception problem) =>
        problem is DriveException.Network or DriveException.Server { status: 429 or >= 500 };
}
