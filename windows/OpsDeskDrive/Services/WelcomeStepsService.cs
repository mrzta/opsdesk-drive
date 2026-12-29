using Microsoft.UI.Xaml;
using OpsDeskDrive.Views;

namespace OpsDeskDrive.Services;

public static class WelcomeStepsService
{
    public static async Task ShowOnceAsync(AppSettings settings, XamlRoot xamlRoot)
    {
        // After signing in from a dialog, they come once that is closed.
        if (settings.WelcomeStepsSeen || DialogForm.IsOpen)
        {
            return;
        }

        settings.WelcomeStepsSeen = true;
        AppSettingsService.Save(settings);

        await DialogForm.ShowAsync(new WelcomeStepsDialog
        {
            XamlRoot = xamlRoot,
        });
    }
}
