using System.Net;
using System.Net.Http;
using System.Net.Sockets;
using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

public static class ErrorText
{
    public static string Format(Exception exception) =>
        FormatError(exception);

    public static string FormatError(Exception? exception)
    {
        if (exception is null)
        {
            return "The app could not complete the action. Try again.";
        }

        if (exception is AggregateException aggregate)
        {
            foreach (var inner in aggregate.Flatten().InnerExceptions)
            {
                var innerText = FormatError(inner);
                if (!innerText.StartsWith("The app could not", StringComparison.Ordinal))
                {
                    return innerText;
                }
            }
        }

        return exception switch
        {
            DriveException.Unauthorized => "Your username or password is incorrect, or your session has expired. Sign in again.",
            DriveException.KeystoreAlreadyExists => "A vault already exists on this server. Sign in instead of registering again.",
            DriveException.Network => "The server could not be reached. Check your connection and try again.",
            // The server says these in words for the person.
            DriveException.Server { status: 403 or 409 or 507, message: { Length: > 0 and < 300 } said }
                when said.Contains(' ') => Sentence(said),
            DriveException.Server server => ServerText(server.status),
            DriveException.Crypto => "The saved data could not be unlocked. Check the password and try again.",
            DriveException.Integrity => "The saved data could not be verified. Try again or restore a recent backup.",
            DriveException.OlderCopy => "The server is showing an older copy of your drive than this PC has seen.",
            DriveException.NotFound => "This item is no longer available. Refresh and try again.",
            DriveException.Io => "A file could not be read or saved. Check the location and try again.",
            DriveException.InvalidArgument invalid => Sentence(invalid.message),
            HttpRequestException => "The server could not be reached. Check your connection and try again.",
            WebException => "The server could not be reached. Check your connection and try again.",
            SocketException => "The server could not be reached. Check your connection and try again.",
            // Written by this app for the person reading it.
            InvalidOperationException { Message.Length: > 0 } known => known.Message,
            TimeoutException => "The server is taking too long to respond. Try again.",
            TaskCanceledException => "The request was interrupted. Try again.",
            OperationCanceledException => "The request was canceled. Try again.",
            UnauthorizedAccessException => "Windows blocked access. Choose an allowed location and try again.",
            IOException => "A file could not be read or saved. Check the location and try again.",
            UriFormatException => "The server address is not valid. Check the address and try again.",
            _ => "The app could not complete the action. Try again."
        };
    }

    private static string Sentence(string text) =>
        text.Length == 0 ? text : char.ToUpperInvariant(text[0]) + text[1..] + (text[^1] is '.' or '!' or '?' ? "" : ".");

    private static string ServerText(ushort status) =>
        status switch
        {
            400 or 422 => "The server did not accept the request. Check the details and try again.",
            401 or 403 => "You are not allowed to do this. Sign in again or check your account.",
            404 => "This item is no longer available. Refresh and try again.",
            409 => "That change conflicts with the current data. Refresh and try again.",
            429 => "Too many requests were sent. Wait a moment and try again.",
            >= 500 => "The server is having trouble. Wait a moment and try again.",
            _ => "The server could not complete the request. Try again."
        };
}
