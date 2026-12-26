using Microsoft.UI.Xaml;
using OpsDeskDrive.Views;

namespace OpsDeskDrive.Services;

public static class WelcomeStepsService
{
    public static async Task ShowOnceAsync(AppSettings settings, XamlRoot xamlRoot)
    {
        if (settings.WelcomeStepsSeen)
        {
            return;
        }

        settings.WelcomeStepsSeen = true;
        AppSettingsService.Save(settings);

        await new WelcomeStepsDialog
        {
            XamlRoot = xamlRoot,
        }.ShowAsync();
    }
}
