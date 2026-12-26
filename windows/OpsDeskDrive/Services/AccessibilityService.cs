using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Automation.Peers;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Media;

namespace OpsDeskDrive.Services;

public static class AccessibilityService
{
    public static void Configure(FrameworkElement root)
    {
        Visit(root);
    }

    private static void Visit(DependencyObject node)
    {
        if (node is Control control)
        {
            var name = AutomationProperties.GetName(control);
            if (string.IsNullOrWhiteSpace(name))
            {
                name = control switch
                {
                    TextBox textBox => textBox.Header?.ToString() ?? textBox.PlaceholderText,
                    PasswordBox passwordBox => passwordBox.Header?.ToString() ?? passwordBox.PlaceholderText,
                    ComboBox comboBox => comboBox.Header?.ToString(),
                    CheckBox checkBox => checkBox.Content as string,
                    ToggleSwitch toggleSwitch => toggleSwitch.Header?.ToString(),
                    ButtonBase { Content: string text } => text,
                    NavigationViewItem item => item.Content as string,
                    _ => null,
                };
                if (!string.IsNullOrWhiteSpace(name))
                {
                    AutomationProperties.SetName(control, name);
                }
            }

            if (control is InfoBar)
            {
                AutomationProperties.SetLiveSetting(control, AutomationLiveSetting.Polite);
            }
        }

        var count = VisualTreeHelper.GetChildrenCount(node);
        for (var i = 0; i < count; i++)
        {
            Visit(VisualTreeHelper.GetChild(node, i));
        }
    }
}
