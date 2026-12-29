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
