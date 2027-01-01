using OpsDesk.Drive.Ffi;
using OpsDeskDrive.Services;
using Xunit;

namespace OpsDeskDrive.Tests;

public class DeviceLinksTests
{
    [Fact]
    public void ACodeThatIsOverIsExplainedAndNotAskedAboutAgain()
    {
        foreach (var over in new DriveException[]
        {
            new DriveException.NotFound("gone"), new DriveException.Integrity("another key"), new DriveException.Crypto("aead"),
        })
        {
            Assert.Equal("This code does not work any more. Start again with a new one.", DeviceLinkProblem.Describe(over));
            Assert.True(DeviceLinkProblem.IsOver(over));
            Assert.False(DeviceLinkProblem.MayPass(over));
        }
        var taken = new DriveException.Server(409, "somebody else has answered this code already; say no on the new device");
        Assert.True(DeviceLinkProblem.IsOver(taken));
        Assert.Equal(
            "Somebody else has answered this code already; say no on the new device.", DeviceLinkProblem.Describe(taken));
    }

    [Fact]
    public void AWrongPasswordOrAMomentWithoutAConnectionDoesNotEndACode()
    {
        foreach (var passing in new DriveException[]
        {
            new DriveException.Network("reset"), new DriveException.Server(429, ""), new DriveException.Server(503, ""),
        })
        {
            Assert.True(DeviceLinkProblem.MayPass(passing));
            Assert.False(DeviceLinkProblem.IsOver(passing));
        }
        var wrong = new DriveException.Server(403, "the current password is wrong");
        Assert.False(DeviceLinkProblem.IsOver(wrong) || DeviceLinkProblem.MayPass(wrong));
        Assert.Equal("The current password is wrong.", DeviceLinkProblem.Describe(wrong));
    }
}
