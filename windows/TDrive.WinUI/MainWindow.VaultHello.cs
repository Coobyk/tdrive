using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Security.Credentials;
using Windows.Security.Credentials.UI;

namespace TDrive.WinUI;

public sealed partial class MainWindow
{
    private const string VaultHelloCredentialResource = "TDrive Vault";
    private string? _pendingVaultHelloPassword;
    private long _pendingVaultHelloDriveId;

    private static string VaultHelloUserName(long driveId) => $"drive:{driveId}";

    private static async Task<bool> IsWindowsHelloAvailableAsync()
    {
        try
        {
            return await UserConsentVerifier.CheckAvailabilityAsync() == UserConsentVerifierAvailability.Available;
        }
        catch
        {
            return false;
        }
    }

    private bool HasVaultHelloCredential(long driveId) => TryGetVaultHelloCredential(driveId) is not null;

    private string? TryGetVaultHelloCredential(long driveId)
    {
        try
        {
            var vault = new PasswordVault();
            var credential = vault.Retrieve(VaultHelloCredentialResource, VaultHelloUserName(driveId));
            credential.RetrievePassword();
            return string.IsNullOrEmpty(credential.Password) ? null : credential.Password;
        }
        catch
        {
            return null;
        }
    }

    private void StoreVaultHelloCredential(long driveId, string password)
    {
        try
        {
            RemoveVaultHelloCredential(driveId);
            var vault = new PasswordVault();
            vault.Add(new PasswordCredential(VaultHelloCredentialResource, VaultHelloUserName(driveId), password));
        }
        catch (Exception ex)
        {
            ShowInfo("Windows Hello", $"Could not save the vault credential in Windows Credential Locker: {ex.Message}", InfoBarSeverity.Warning);
        }
    }

    private void RemoveVaultHelloCredential(long driveId)
    {
        try
        {
            var vault = new PasswordVault();
            var credential = vault.Retrieve(VaultHelloCredentialResource, VaultHelloUserName(driveId));
            vault.Remove(credential);
        }
        catch
        {
        }
    }

    private void PrepareVaultHelloEnrollment(string password)
    {
        if (_currentChannel is null) return;
        _pendingVaultHelloDriveId = _currentChannel.Id;
        _pendingVaultHelloPassword = password;
    }

    private void CompleteVaultHelloEnrollmentIfNeeded()
    {
        if (!_vaultUnlocked || _currentChannel is null || _pendingVaultHelloPassword is null) return;
        if (_pendingVaultHelloDriveId != _currentChannel.Id) return;
        StoreVaultHelloCredential(_currentChannel.Id, _pendingVaultHelloPassword);
        _pendingVaultHelloPassword = null;
    }

    private async Task<string?> VerifyHelloAndGetVaultPasswordAsync(long driveId)
    {
        if (!await IsWindowsHelloAvailableAsync()) return null;
        try
        {
            var result = await UserConsentVerifier.RequestVerificationAsync("Verify your identity to unlock this TDrive vault");
            return result == UserConsentVerificationResult.Verified
                ? TryGetVaultHelloCredential(driveId)
                : null;
        }
        catch
        {
            return null;
        }
    }

    private async Task HandleVaultActionAsync()
    {
        if (!_vaultConfigured)
        {
            await ShowEnableVaultDialogAsync();
        }
        else if (_vaultUnlocked)
        {
            _core.LockVault();
        }
        else
        {
            await ShowUnlockVaultDialogAsync();
        }
    }

    private async Task ShowEnableVaultDialogAsync()
    {
        var helloAvailable = await IsWindowsHelloAvailableAsync();
        var pw = new PasswordBox { Header = "Vault passphrase" };
        var hint = new TextBox { Header = "Hint (optional)", PlaceholderText = "Stored unencrypted in the channel" };
        var helloToggle = new ToggleSwitch
        {
            Header = "Unlock with Windows Hello",
            OnContent = "Save this vault in Windows Credential Locker",
            OffContent = "Ask for the passphrase every time",
            IsEnabled = helloAvailable
        };
        var stack = new StackPanel { Spacing = 10, MinWidth = 360 };
        stack.Children.Add(new TextBlock
        {
            Text = "Client-side ChaCha20-Poly1305 encryption protects future uploads with a passphrase only you know.",
            TextWrapping = TextWrapping.Wrap
        });
        stack.Children.Add(pw);
        stack.Children.Add(hint);
        stack.Children.Add(helloToggle);
        if (!helloAvailable)
        {
            stack.Children.Add(new TextBlock
            {
                Text = "Windows Hello is not available or is not configured for this user.",
                FontSize = 12,
                Foreground = new Microsoft.UI.Xaml.Media.SolidColorBrush(Microsoft.UI.Colors.Gray),
                TextWrapping = TextWrapping.Wrap
            });
        }

        var dialog = new ContentDialog
        {
            Title = "Enable drive encryption",
            Content = stack,
            PrimaryButtonText = "Enable",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };
        if (await dialog.ShowAsync() == ContentDialogResult.Primary && !string.IsNullOrEmpty(pw.Password))
        {
            if (helloAvailable && helloToggle.IsOn)
            {
                PrepareVaultHelloEnrollment(pw.Password);
            }
            _core.EnableEncryption(pw.Password, hint.Text.Trim());
        }
    }

    private async Task ShowUnlockVaultDialogAsync()
    {
        if (_currentChannel is null) return;
        var driveId = _currentChannel.Id;
        var helloAvailable = await IsWindowsHelloAvailableAsync();
        var hasCredential = HasVaultHelloCredential(driveId);

        var pw = new PasswordBox { Header = "Vault passphrase" };
        var statusText = new TextBlock
        {
            FontSize = 12,
            Foreground = new Microsoft.UI.Xaml.Media.SolidColorBrush(Microsoft.UI.Colors.Gray),
            TextWrapping = TextWrapping.Wrap
        };
        var helloToggle = new ToggleSwitch
        {
            Header = "Unlock with Windows Hello",
            OnContent = "Use Windows Hello for this vault",
            OffContent = "Ask for the passphrase every time",
            IsOn = hasCredential,
            IsEnabled = helloAvailable
        };
        var helloButton = new Button
        {
            Content = "Use Windows Hello",
            Style = Application.Current.Resources["AccentButtonStyle"] as Style,
            HorizontalAlignment = HorizontalAlignment.Stretch,
            Visibility = helloAvailable && hasCredential ? Visibility.Visible : Visibility.Collapsed
        };

        var stack = new StackPanel { Spacing = 10, MinWidth = 360 };
        if (!string.IsNullOrWhiteSpace(_vaultHint))
        {
            stack.Children.Add(new TextBlock { Text = $"Hint: {_vaultHint}", TextWrapping = TextWrapping.Wrap });
        }
        stack.Children.Add(helloButton);
        stack.Children.Add(pw);
        stack.Children.Add(helloToggle);
        stack.Children.Add(statusText);
        if (!helloAvailable)
        {
            statusText.Text = "Windows Hello is not available or is not configured for this user.";
        }

        var dialog = new ContentDialog
        {
            Title = "Unlock encrypted drive",
            Content = stack,
            PrimaryButtonText = "Unlock",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            XamlRoot = Content.XamlRoot
        };

        helloButton.Click += async (_, _) =>
        {
            helloButton.IsEnabled = false;
            statusText.Text = "Verifying with Windows Hello...";
            var password = await VerifyHelloAndGetVaultPasswordAsync(driveId);
            if (password is not null)
            {
                dialog.Hide();
                _core.UnlockVault(password);
            }
            else
            {
                statusText.Text = "Windows Hello verification was canceled or failed. Enter the vault passphrase instead.";
                helloButton.IsEnabled = true;
            }
        };

        if (await dialog.ShowAsync() == ContentDialogResult.Primary && !string.IsNullOrEmpty(pw.Password))
        {
            if (helloAvailable && helloToggle.IsOn)
            {
                PrepareVaultHelloEnrollment(pw.Password);
            }
            else if (!helloToggle.IsOn)
            {
                RemoveVaultHelloCredential(driveId);
            }
            _core.UnlockVault(pw.Password);
        }
    }
}
