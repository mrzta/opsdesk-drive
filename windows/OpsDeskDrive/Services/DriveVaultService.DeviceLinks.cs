using OpsDesk.Drive.Ffi;

namespace OpsDeskDrive.Services;

/// <summary>Signing in devices with a QR code. The key goes across sealed inside drive_ffi.dll.</summary>
public sealed partial class DriveVaultService
{
    internal static Task<IDeviceLinkWait> AskToSignInAsync(string serverUrl) =>
        Task.Run<IDeviceLinkWait>(() => new Wait(NewDeviceLink.Ask(serverUrl.Trim(), null)));

    internal IDeviceLinkOffer OfferToSignIn() =>
        new Offer(RequireClient(), SignedInEmail ?? string.Empty);

    /// <summary>Uses what the other device handed over, as after signing in with the password.</summary>
    internal Task<SignedInResult> UseLinkedSignInAsync(string serverUrl, LinkedSignIn linked) =>
        Task.Run(() =>
        {
            var url = serverUrl.Trim();
            var suite = AttachSessionClient(url, linked.SessionToken, linked.Username, linked.KekBase64);
            return new SignedInResult(linked.SessionToken, linked.Username, linked.KekBase64, suite);
        });

    private sealed class Wait(NewDeviceLink device) : IDeviceLinkWait
    {
        public string Text { get; } = device.Shown()?.Text ?? string.Empty;

        public string Digits { get; } = device.Digits();

        public TimeSpan GoodFor { get; } = TimeSpan.FromSeconds(device.GoodForSeconds());

        public Task<LinkedSignIn?> CollectAsync() => Task.Run(() =>
        {
            try
            {
                return device.Collect() is { } linked
                    ? new LinkedSignIn(linked.Session.SessionToken, linked.Session.KekB64, linked.Username)
                    : null;
            }
            catch (DriveException.NotFound)
            {
                // The last part is for when the yes came, and the connection was gone just then.
                throw new InvalidOperationException(
                    "The other device said no, or it took too long. Start again with a new code. If you did say yes, " +
                    "look under Devices there and sign out the extra one.");
            }
        });

        public Task TurnDownAsync() => Task.Run(device.TurnDown);

        public void Dispose() => device.Dispose();
    }

    private sealed class Offer(DriveClient client, string username) : IDeviceLinkOffer
    {
        private string? _code;

        public Task<(string Text, TimeSpan GoodFor)> StartAsync() => Task.Run(() =>
        {
            var offer = client.OfferDeviceLink();
            _code = offer.Code;
            return (offer.Text, TimeSpan.FromSeconds(offer.GoodForSeconds));
        });

        public Task<string?> DigitsAsync() => Task.Run(() => client.DeviceLinkDigits(Code));

        public Task ApproveAsync(string digits, string password) =>
            Task.Run(() => client.ApproveDeviceLink(Code, digits, username, password));

        public Task<bool> RefuseAsync() => Task.Run(() =>
        {
            try
            {
                if (_code is not null)
                {
                    client.RefuseDeviceLink(_code);
                }
                return true;
            }
            catch (Exception)
            {
                // Without a yes, it runs out by itself.
                return false;
            }
        });

        private string Code => _code ?? throw new InvalidOperationException("There is no code yet.");
    }
}
