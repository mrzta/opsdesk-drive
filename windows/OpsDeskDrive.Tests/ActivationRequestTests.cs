using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class ActivationRequestTests
{
    private const string Id = "0f8fad5b-d9cb-469f-a165-70867728950e";

    [Fact]
    public void ParsesOpenAndVersionHistoryArguments()
    {
        var open = ActivationRequest.Parse(["OpsDeskDrive.exe", $"--open-item={Id}"]);
        Assert.Equal(ActivationAction.OpenItem, open.Action);
        Assert.Equal(Id, open.NodeId);

        var versions = ActivationRequest.Parse(["OpsDeskDrive.exe", $"--version-history={Id.ToUpperInvariant()}"]);
        Assert.Equal(ActivationAction.VersionHistory, versions.Action);
        Assert.Equal(Id, versions.NodeId);
    }

    [Theory]
    [InlineData("--open-item=")]
    [InlineData("--open-item=not-an-id")]
    [InlineData("--open-item=0f8fad5bd9cb469fa16570867728950e")]
    [InlineData("--open-item={0f8fad5b-d9cb-469f-a165-70867728950e}")]
    [InlineData("--open-item=0f8fad5b-d9cb-469f-a165-70867728950e ")]
    [InlineData("--open-item=0f8fad5b-d9cb-469f-a165-70867728950e/../../x")]
    [InlineData("--version-history=0f8fad5b-d9cb-469f-a165-70867728950")]
    public void RefusesMalformedIds(string argument)
    {
        var request = ActivationRequest.Parse(["OpsDeskDrive.exe", argument]);
        Assert.Equal(ActivationAction.None, request.Action);
        Assert.Null(request.NodeId);
    }

    [Theory]
    [InlineData("opsdeskdrive://join?server=drive.example.com#K7QF-92MD-WX4T-HB3N", "drive.example.com")]
    [InlineData("opsdeskdrive://join/?server=drive.example.com#K7QF-92MD-WX4T-HB3N", "drive.example.com")]
    [InlineData("opsdeskdrive://join?server=drive.example.com%3A9443#K7QF-92MD-WX4T-HB3N", "drive.example.com:9443")]
    public void ReadsInvitations(string link, string server)
    {
        var request = ActivationRequest.Parse(["OpsDeskDrive.exe", link]);
        Assert.Equal(ActivationAction.Join, request.Action);
        Assert.Equal((server, "K7QF-92MD-WX4T-HB3N"), (request.Server, request.Code));
        // The same for the copy that runs already.
        Assert.Equal(request, ActivationRequest.ParseMessage(request.ToMessage()));
    }

    [Fact]
    public void AnInvitationCanSuggestAUsername()
    {
        var request = ActivationRequest.Parse(["opsdeskdrive://join?server=drive.example.com&name=anna#K7QF-92MD-WX4T-HB3N"]);
        Assert.Equal(("drive.example.com", "anna"), (request.Server, request.Name));
        Assert.Equal(request, ActivationRequest.ParseMessage(request.ToMessage()));
    }

    [Theory]
    [InlineData("opsdeskdrive://join")]
    [InlineData("opsdeskdrive://join?server=drive.example.com&name=an%20na#K7QF-92MD-WX4T-HB3N")]
    [InlineData("opsdeskdrive://join?server=drive.example.com&name=#K7QF-92MD-WX4T-HB3N")]
    [InlineData("opsdeskdrive://join?server=drive.example.com")]
    [InlineData("opsdeskdrive://join?server=drive.example.com#short")]
    [InlineData("opsdeskdrive://join?server=drive.example.com/evil#K7QF-92MD-WX4T-HB3N")]
    [InlineData("opsdeskdrive://join?server=me@evil.example#K7QF-92MD-WX4T-HB3N")]
    [InlineData("opsdeskdrive://join?server=drive.example.com#K7QF-92MD-WX4T-HB3N\n--open-item=x")]
    [InlineData("opsdeskdrive://other?server=drive.example.com#K7QF-92MD-WX4T-HB3N")]
    public void RefusesMalformedInvitations(string link)
    {
        Assert.Equal(ActivationAction.None, ActivationRequest.Parse(["OpsDeskDrive.exe", link]).Action);
        Assert.Equal(ActivationAction.None, ActivationRequest.ParseMessage(link).Action);
    }

    [Theory]
    [InlineData("opsdeskdrive://shared?server=drive.example.com#folder.{0}.{1}", "drive.example.com")]
    [InlineData("opsdeskdrive://shared/?server=drive.example.com%3A8443#folder.{0}.{1}", "drive.example.com:8443")]
    public void ReadsInvitationsToSharedFolders(string link, string server)
    {
        link = string.Format(link, new string('0', 32), new string('A', 43));
        var request = ActivationRequest.Parse(["OpsDeskDrive.exe", link]);
        Assert.Equal((ActivationAction.SharedFolder, server), (request.Action, request.Server));
        Assert.Equal(request, ActivationRequest.ParseMessage(request.ToMessage()));
    }

    [Theory]
    [InlineData("opsdeskdrive://shared?server=drive.example.com")]
    [InlineData("opsdeskdrive://shared?server=drive.example.com#folder.0.A")]
    [InlineData("opsdeskdrive://shared?server=me@evil.example#folder.{0}.{1}")]
    [InlineData("opsdeskdrive://shared?server=drive.example.com#folder.{0}.{1}\n--open-item=x")]
    public void RefusesMalformedInvitationsToSharedFolders(string link) =>
        Assert.Equal(ActivationAction.None, ActivationRequest.Parse(
            [string.Format(link, new string('0', 32), new string('A', 43))]).Action);

    [Fact]
    public void RefusesTwoTargets()
    {
        var request = ActivationRequest.Parse(
            ["OpsDeskDrive.exe", $"--open-item={Id}", $"--version-history={Id}"]);
        Assert.Equal(ActivationAction.None, request.Action);
    }

    [Fact]
    public void IgnoresUnrelatedArguments()
    {
        var request = ActivationRequest.Parse(["OpsDeskDrive.exe", "--smoke-test", "--sample=files"]);
        Assert.Equal(ActivationAction.None, request.Action);
    }

    [Fact]
    public void MessagesRoundTripAndRejectOtherText()
    {
        var open = new ActivationRequest(ActivationAction.OpenItem, Id);
        Assert.Equal(open, ActivationRequest.ParseMessage(open.ToMessage()));
        var versions = new ActivationRequest(ActivationAction.VersionHistory, Id);
        Assert.Equal(versions, ActivationRequest.ParseMessage(versions.ToMessage()));
        Assert.Equal(ActivationAction.None, ActivationRequest.ParseMessage("open not-an-id").Action);
        Assert.Equal(ActivationAction.None, ActivationRequest.ParseMessage("delete " + Id).Action);
        Assert.Equal(ActivationAction.None, ActivationRequest.ParseMessage(null).Action);
    }
}
