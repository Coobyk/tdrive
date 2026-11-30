using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Windows.Storage.Pickers;
using WinRT.Interop;

namespace TDrive.WinUI;

public sealed class ImportCollisionDto
{
    [JsonPropertyName("path")]
    public string Path { get; set; } = string.Empty;

    [JsonPropertyName("incoming_kind")]
    public string IncomingKind { get; set; } = string.Empty;

    [JsonPropertyName("existing_kind")]
    public string ExistingKind { get; set; } = string.Empty;
}

public sealed class ImportCollisionAnalysisDto
{
    [JsonPropertyName("folder_collisions")]
    public int FolderCollisions { get; set; }

    [JsonPropertyName("file_collisions")]
    public int FileCollisions { get; set; }

    [JsonPropertyName("samples")]
    public List<ImportCollisionDto> Samples { get; set; } = [];
}

public sealed class ImportPlanDto
{
    [JsonPropertyName("files")]
    public int Files { get; set; }

    [JsonPropertyName("folders")]
    public int Folders { get; set; }

    [JsonPropertyName("bytes")]
    public long Bytes { get; set; }

    [JsonPropertyName("oversize")]
    public int Oversize { get; set; }

    [JsonPropertyName("empty")]
    public int Empty { get; set; }

    [JsonPropertyName("archives")]
    public int Archives { get; set; }

    [JsonPropertyName("ignored")]
    public int Ignored { get; set; }

    [JsonPropertyName("max_bytes")]
    public long MaxBytes { get; set; }

    [JsonPropertyName("max_items")]
    public int MaxItems { get; set; }

    [JsonPropertyName("limit_exceeded")]
    public bool LimitExceeded { get; set; }

    [JsonPropertyName("error_count")]
    public int ErrorCount { get; set; }

    [JsonPropertyName("errors")]
    public List<string> Errors { get; set; } = [];

    [JsonPropertyName("collisions")]
    public ImportCollisionAnalysisDto Collisions { get; set; } = new();
}

public sealed class ImportFailureDto
{
    [JsonPropertyName("path")]
    public string Path { get; set; } = string.Empty;

    [JsonPropertyName("message")]
    public string Message { get; set; } = string.Empty;

    [JsonPropertyName("code")]
    public string Code { get; set; } = string.Empty;

    [JsonPropertyName("retryable")]
    public bool Retryable { get; set; }
}

public sealed partial class MainWindow
{
    private sealed class ImportExecutionContext
    {
        public required string Path { get; init; }
        public required string Parent { get; init; }
        public required string Mode { get; init; }
        public required string FolderPolicy { get; init; }
        public required string FilePolicy { get; init; }
    }

    private sealed class ImportPlanDialogState
    {
        public required string RequestId { get; init; }
        public required string Path { get; init; }
        public required string Parent { get; init; }
        public required ContentDialog Dialog { get; init; }
        public required ProgressRing LoadingRing { get; init; }
        public required TextBlock StatusText { get; init; }
        public required TextBlock SummaryText { get; init; }
        public required TextBlock DetailText { get; init; }
        public required TextBlock CollisionText { get; init; }
        public required TextBlock ErrorText { get; init; }
        public required StackPanel OptionsPanel { get; init; }
        public required RadioButton ExtractMode { get; init; }
        public required RadioButton AsIsMode { get; init; }
        public required ComboBox FolderPolicy { get; init; }
        public required ComboBox FilePolicy { get; init; }
        public ImportPlanDto? Plan { get; set; }
    }

    private ImportPlanDialogState? _activeImportPlanState;
    private readonly Dictionary<string, ImportExecutionContext> _importExecutionsById = [];
    private readonly List<ImportExecutionContext> _unmatchedImportExecutions = [];
    private readonly Dictionary<string, ImportExecutionContext> _asIsImportByTransferId = [];
    private readonly List<ImportExecutionContext> _unmatchedAsIsImports = [];

    private async void ImportArchive_Click(object sender, RoutedEventArgs e) => await PickArchiveForImportAsync();

    private async Task PickArchiveForImportAsync()
    {
        if (_currentChannel is null)
        {
            ShowInfo("No drive open", "Open a drive before importing an archive.", InfoBarSeverity.Warning);
            return;
        }

        var picker = new FileOpenPicker();
        InitializeWithWindow.Initialize(picker, WindowNative.GetWindowHandle(this));
        picker.FileTypeFilter.Add(".zip");
        picker.FileTypeFilter.Add(".tar");
        picker.FileTypeFilter.Add(".tgz");
        picker.FileTypeFilter.Add(".gz");
        var file = await picker.PickSingleFileAsync();
        if (file is null || string.IsNullOrWhiteSpace(file.Path)) return;
        await ShowImportPlanDialogAsync(file.Path);
    }

    private static ComboBoxItem ImportPolicyItem(string content, string tag) =>
        new() { Content = content, Tag = tag };

    private async Task ShowImportPlanDialogAsync(string path)
    {
        var requestId = Guid.NewGuid().ToString("N");
        var loadingRing = new ProgressRing { IsActive = true, Width = 28, Height = 28, HorizontalAlignment = HorizontalAlignment.Center };
        var statusText = new TextBlock
        {
            Text = "Scanning archive and comparing it with the destination...",
            TextWrapping = TextWrapping.Wrap,
            HorizontalAlignment = HorizontalAlignment.Center
        };
        var summaryText = new TextBlock { TextWrapping = TextWrapping.Wrap, Style = Application.Current.Resources["BodyStrongTextBlockStyle"] as Style };
        var detailText = new TextBlock { TextWrapping = TextWrapping.Wrap, FontSize = 12 };
        var collisionText = new TextBlock { TextWrapping = TextWrapping.Wrap, FontSize = 12 };
        var errorText = new TextBlock { TextWrapping = TextWrapping.Wrap, FontSize = 12 };

        var extractMode = new RadioButton
        {
            Content = "Extract archive into real TDrive folders and files",
            IsChecked = true,
            GroupName = "ArchiveImportMode"
        };
        var asIsMode = new RadioButton
        {
            Content = "Upload archive as one file without extracting",
            GroupName = "ArchiveImportMode"
        };
        var folderPolicy = new ComboBox { Header = "When a folder already exists", HorizontalAlignment = HorizontalAlignment.Stretch };
        folderPolicy.Items.Add(ImportPolicyItem("Create a numbered folder", "numbered"));
        folderPolicy.Items.Add(ImportPolicyItem("Merge into the existing folder", "merge"));
        folderPolicy.SelectedIndex = 0;
        var filePolicy = new ComboBox { Header = "When a file already exists", HorizontalAlignment = HorizontalAlignment.Stretch };
        filePolicy.Items.Add(ImportPolicyItem("Keep both files", "keep_both"));
        filePolicy.Items.Add(ImportPolicyItem("Skip the incoming file", "skip"));
        filePolicy.SelectedIndex = 0;

        void UpdatePolicyInputs()
        {
            var extracting = extractMode.IsChecked == true;
            folderPolicy.IsEnabled = extracting;
            filePolicy.IsEnabled = extracting;
        }
        extractMode.Checked += (_, _) => UpdatePolicyInputs();
        asIsMode.Checked += (_, _) => UpdatePolicyInputs();
        UpdatePolicyInputs();

        var optionsPanel = new StackPanel { Spacing = 10, Visibility = Visibility.Collapsed };
        optionsPanel.Children.Add(extractMode);
        optionsPanel.Children.Add(asIsMode);
        optionsPanel.Children.Add(folderPolicy);
        optionsPanel.Children.Add(filePolicy);

        var stack = new StackPanel { Spacing = 10, MinWidth = 520 };
        stack.Children.Add(loadingRing);
        stack.Children.Add(statusText);
        stack.Children.Add(summaryText);
        stack.Children.Add(detailText);
        stack.Children.Add(collisionText);
        stack.Children.Add(errorText);
        stack.Children.Add(optionsPanel);

        var dialog = new ContentDialog
        {
            Title = $"Import {Path.GetFileName(path)}",
            Content = stack,
            PrimaryButtonText = "Import",
            CloseButtonText = "Cancel",
            DefaultButton = ContentDialogButton.Primary,
            IsPrimaryButtonEnabled = false,
            XamlRoot = Content.XamlRoot
        };
        var state = new ImportPlanDialogState
        {
            RequestId = requestId,
            Path = path,
            Parent = _cwd,
            Dialog = dialog,
            LoadingRing = loadingRing,
            StatusText = statusText,
            SummaryText = summaryText,
            DetailText = detailText,
            CollisionText = collisionText,
            ErrorText = errorText,
            OptionsPanel = optionsPanel,
            ExtractMode = extractMode,
            AsIsMode = asIsMode,
            FolderPolicy = folderPolicy,
            FilePolicy = filePolicy
        };
        _activeImportPlanState = state;
        dialog.Closed += (_, _) =>
        {
            if (ReferenceEquals(_activeImportPlanState, state)) _activeImportPlanState = null;
        };

        _core.PlanImport(requestId, [path], _cwd, extractArchives: true);
        var result = await dialog.ShowAsync();
        if (result != ContentDialogResult.Primary || state.Plan is null) return;

        var mode = asIsMode.IsChecked == true ? "upload_as_is" : "extract";
        var selectedFolderPolicy = (folderPolicy.SelectedItem as ComboBoxItem)?.Tag as string ?? "numbered";
        var selectedFilePolicy = (filePolicy.SelectedItem as ComboBoxItem)?.Tag as string ?? "keep_both";
        StartArchiveImport(new ImportExecutionContext
        {
            Path = path,
            Parent = state.Parent,
            Mode = mode,
            FolderPolicy = selectedFolderPolicy,
            FilePolicy = selectedFilePolicy
        });
    }

    private void StartArchiveImport(ImportExecutionContext context)
    {
        if (context.Mode == "extract")
        {
            _unmatchedImportExecutions.Add(context);
        }
        else
        {
            _unmatchedAsIsImports.Add(context);
        }
        _core.ImportArchive(context.Path, context.Parent, context.Mode, context.FolderPolicy, context.FilePolicy);
        ShowInfo("Import started", $"{Path.GetFileName(context.Path)} is being imported. Progress appears in the transfers panel.", InfoBarSeverity.Informational);
    }

    private void ApplyImportPlan(JsonElement root)
    {
        var id = root.TryGetProperty("id", out var idProp) ? idProp.GetString() : null;
        var state = _activeImportPlanState;
        if (state is null || id != state.RequestId || !root.TryGetProperty("plan", out var planProp)) return;
        var plan = JsonSerializer.Deserialize<ImportPlanDto>(planProp.GetRawText());
        if (plan is null) return;

        state.Plan = plan;
        state.LoadingRing.IsActive = false;
        state.LoadingRing.Visibility = Visibility.Collapsed;
        state.StatusText.Text = "Review the extraction plan, then choose how to import.";
        state.SummaryText.Text = $"{plan.Files:N0} file(s) · {plan.Folders:N0} folder(s) · {UnadoptedDto.FormatBytes(plan.Bytes)}";

        var details = new StringBuilder();
        details.Append($"{plan.Oversize:N0} oversize · {plan.Empty:N0} empty · {plan.Ignored:N0} ignored · {plan.Archives:N0} nested archive(s)");
        details.AppendLine();
        details.Append($"Limits: {UnadoptedDto.FormatBytes(plan.MaxBytes)} per file · {plan.MaxItems:N0} items");
        if (plan.LimitExceeded)
        {
            details.Append(" — items beyond these limits will be skipped");
        }
        state.DetailText.Text = details.ToString();

        var collisions = plan.Collisions;
        if (collisions.FolderCollisions == 0 && collisions.FileCollisions == 0)
        {
            state.CollisionText.Text = "No collisions with the destination were found.";
        }
        else
        {
            var collisionDetails = new StringBuilder();
            collisionDetails.AppendLine($"{collisions.FolderCollisions:N0} folder collision(s), {collisions.FileCollisions:N0} file collision(s).");
            foreach (var sample in collisions.Samples.Take(4))
            {
                collisionDetails.AppendLine($"• {sample.Path}: incoming {sample.IncomingKind}, existing {sample.ExistingKind}");
            }
            state.CollisionText.Text = collisionDetails.ToString().TrimEnd();
        }

        if (plan.ErrorCount > 0)
        {
            var errorDetails = new StringBuilder();
            errorDetails.AppendLine($"{plan.ErrorCount:N0} scan issue(s):");
            foreach (var error in plan.Errors.Take(4))
            {
                errorDetails.AppendLine($"• {error}");
            }
            state.ErrorText.Text = errorDetails.ToString().TrimEnd();
        }
        else
        {
            state.ErrorText.Text = string.Empty;
        }

        state.OptionsPanel.Visibility = Visibility.Visible;
        state.Dialog.IsPrimaryButtonEnabled = true;
    }

    // The backend renames colliding uploads to "stem (N).ext", so an as-is
    // import transfer may surface under the numbered variant of the archive
    // file name rather than the exact name.
    private static bool MatchesAsIsImportLabel(string fileName, string label)
    {
        if (string.Equals(fileName, label, StringComparison.OrdinalIgnoreCase)) return true;
        var dot = fileName.LastIndexOf('.');
        var stem = dot > 0 ? fileName[..dot] : fileName;
        var ext = dot > 0 ? fileName[dot..] : string.Empty;
        if (!label.StartsWith(stem + " (", StringComparison.OrdinalIgnoreCase)) return false;
        if (!label.EndsWith(ext, StringComparison.OrdinalIgnoreCase)) return false;
        var middleLength = label.Length - stem.Length - 2 - ext.Length;
        if (middleLength < 2) return false;
        var middle = label.Substring(stem.Length + 2, middleLength);
        return middle.EndsWith(')') && int.TryParse(middle.AsSpan(0, middle.Length - 1), out _);
    }

    private void NotifyImportPlanError(string message)
    {
        var state = _activeImportPlanState;
        if (state is null) return;
        state.LoadingRing.IsActive = false;
        state.LoadingRing.Visibility = Visibility.Collapsed;
        state.StatusText.Text = "Could not scan this archive.";
        state.ErrorText.Text = message;
        state.Dialog.IsPrimaryButtonEnabled = false;
    }

    private void TrackImportTransfer(string transferId, string label, string state, long totalBytes)
    {
        if (transferId.StartsWith("imp:", StringComparison.Ordinal))
        {
            var importId = transferId[4..];
            if (_importExecutionsById.ContainsKey(importId)) return;
            var index = _unmatchedImportExecutions.FindIndex(c =>
                string.Equals(Path.GetFileName(c.Path), label, StringComparison.OrdinalIgnoreCase));
            if (index < 0 && _unmatchedImportExecutions.Count == 1) index = 0;
            if (index < 0) return;
            var context = _unmatchedImportExecutions[index];
            _unmatchedImportExecutions.RemoveAt(index);
            _importExecutionsById[importId] = context;
            return;
        }

        if (!transferId.StartsWith("up:", StringComparison.Ordinal)) return;
        if (!_asIsImportByTransferId.TryGetValue(transferId, out var asIsContext))
        {
            var index = _unmatchedAsIsImports.FindIndex(c =>
                MatchesAsIsImportLabel(Path.GetFileName(c.Path), label));
            if (index < 0) return;
            asIsContext = _unmatchedAsIsImports[index];
            _unmatchedAsIsImports.RemoveAt(index);
            _asIsImportByTransferId[transferId] = asIsContext;
            if (_transfersById.TryGetValue(transferId, out var vm))
            {
                vm.DetailText = "Archive import · uploading as one file";
            }
        }

        if (state is not ("done" or "failed")) return;
        _asIsImportByTransferId.Remove(transferId);
        CompleteAsIsImport(asIsContext, state, totalBytes);
    }

    private void CompleteAsIsImport(ImportExecutionContext context, string state, long totalBytes)
    {
        var fileName = Path.GetFileName(context.Path);
        if (state == "done")
        {
            ShowInfo(
                $"Import complete: {fileName}",
                $"Archive uploaded as one file ({UnadoptedDto.FormatBytes(totalBytes)}).",
                InfoBarSeverity.Success);
            return;
        }

        if (state == "failed")
        {
            Action retry = () => StartArchiveImport(context);
            ShowInfo(
                $"Import failed: {fileName}",
                "The archive upload did not complete. Retry starts the same archive import again.",
                InfoBarSeverity.Error,
                actionLabel: "Retry import",
                action: retry);
        }
    }

    private ImportExecutionContext? MatchImportExecution(string importId)
    {
        if (_importExecutionsById.TryGetValue(importId, out var context)) return context;
        if (_unmatchedImportExecutions.Count == 1)
        {
            context = _unmatchedImportExecutions[0];
            _unmatchedImportExecutions.RemoveAt(0);
            _importExecutionsById[importId] = context;
            return context;
        }
        return null;
    }

    private TransferViewModel GetOrCreateImportTransfer(string importId, string? activeFile = null)
    {
        var transferId = $"imp:{importId}";
        if (!_transfersById.TryGetValue(transferId, out var vm))
        {
            vm = new TransferViewModel
            {
                Id = transferId,
                Label = string.IsNullOrWhiteSpace(activeFile) ? "Archive import" : activeFile
            };
            _transfersById[transferId] = vm;
            _transfers.Insert(0, vm);
        }
        return vm;
    }

    private static string ImportPhaseLabel(string phase) => phase switch
    {
        "scanning" => "Scanning",
        "extracting" => "Extracting",
        "creating_folders" => "Creating folders",
        "uploading" => "Uploading",
        "completed" => "Completed",
        "failed" => "Failed",
        _ => phase
    };

    private void ApplyImportProgress(JsonElement root)
    {
        var id = root.TryGetProperty("id", out var idProp) ? idProp.GetString() : null;
        if (string.IsNullOrEmpty(id)) return;
        MatchImportExecution(id);

        var phase = root.TryGetProperty("phase", out var phaseProp) ? phaseProp.GetString() ?? "scanning" : "scanning";
        var totalFiles = root.TryGetProperty("total_files", out var totalFilesProp) ? totalFilesProp.GetInt32() : 0;
        var completedFiles = root.TryGetProperty("completed_files", out var completedFilesProp) ? completedFilesProp.GetInt32() : 0;
        var failedFiles = root.TryGetProperty("failed_files", out var failedFilesProp) ? failedFilesProp.GetInt32() : 0;
        var skippedFiles = root.TryGetProperty("skipped_files", out var skippedFilesProp) ? skippedFilesProp.GetInt32() : 0;
        var totalBytes = root.TryGetProperty("total_bytes", out var totalBytesProp) ? totalBytesProp.GetInt64() : 0;
        var completedBytes = root.TryGetProperty("completed_bytes", out var completedBytesProp) ? completedBytesProp.GetInt64() : 0;
        var activeFile = root.TryGetProperty("active_file", out var activeFileProp) && activeFileProp.ValueKind == JsonValueKind.String
            ? activeFileProp.GetString()
            : null;

        var vm = GetOrCreateImportTransfer(id, activeFile);
        vm.Sent = completedBytes;
        vm.Total = totalBytes;
        vm.State = phase switch
        {
            "completed" => "done",
            "failed" => "failed",
            _ => "active"
        };
        var activeText = string.IsNullOrWhiteSpace(activeFile) ? string.Empty : $" · {activeFile}";
        vm.DetailText = $"{ImportPhaseLabel(phase)} · {completedFiles:N0}/{totalFiles:N0} file(s) · {failedFiles:N0} failed · {skippedFiles:N0} skipped{activeText}";
        UpdateTransfersHeader();
    }

    private void ApplyImportFinished(JsonElement root)
    {
        var id = root.TryGetProperty("id", out var idProp) ? idProp.GetString() : null;
        if (string.IsNullOrEmpty(id)) return;
        var context = MatchImportExecution(id);
        var status = root.TryGetProperty("status", out var statusProp) ? statusProp.GetString() ?? "failed" : "failed";
        var filesUploaded = root.TryGetProperty("files_uploaded", out var uploadedProp) ? uploadedProp.GetInt32() : 0;
        var filesFailed = root.TryGetProperty("files_failed", out var failedProp) ? failedProp.GetInt32() : 0;
        var filesSkipped = root.TryGetProperty("files_skipped", out var skippedProp) ? skippedProp.GetInt32() : 0;
        var filesUnattempted = root.TryGetProperty("files_unattempted", out var unattemptedProp) ? unattemptedProp.GetInt32() : 0;
        var foldersCreated = root.TryGetProperty("folders_created", out var createdProp) ? createdProp.GetInt32() : 0;
        var foldersMerged = root.TryGetProperty("folders_merged", out var mergedProp) ? mergedProp.GetInt32() : 0;
        var bytesUploaded = root.TryGetProperty("bytes_uploaded", out var bytesProp) ? bytesProp.GetInt64() : 0;
        var errorCount = root.TryGetProperty("error_count", out var errorCountProp) ? errorCountProp.GetInt32() : 0;

        var errors = root.TryGetProperty("errors", out var errorsProp)
            ? JsonSerializer.Deserialize<List<string>>(errorsProp.GetRawText()) ?? []
            : [];
        var failures = root.TryGetProperty("failures", out var failuresProp)
            ? JsonSerializer.Deserialize<List<ImportFailureDto>>(failuresProp.GetRawText()) ?? []
            : [];

        var vm = GetOrCreateImportTransfer(id);
        vm.State = status == "done" ? "done" : "failed";
        vm.DetailText = $"{filesUploaded:N0} uploaded · {filesFailed:N0} failed · {filesSkipped:N0} skipped · {filesUnattempted:N0} unattempted";
        UpdateTransfersHeader();

        var message = new StringBuilder();
        message.AppendLine($"{filesUploaded:N0} file(s) uploaded ({UnadoptedDto.FormatBytes(bytesUploaded)}), {filesFailed:N0} failed, {filesSkipped:N0} skipped, {filesUnattempted:N0} unattempted.");
        message.AppendLine($"{foldersCreated:N0} folder(s) created, {foldersMerged:N0} merged.");
        foreach (var failure in failures.Take(4))
        {
            message.AppendLine($"• {failure.Path}: {failure.Message}");
        }
        if (failures.Count == 0)
        {
            foreach (var error in errors.Take(3))
            {
                message.AppendLine($"• {error}");
            }
        }
        if (errorCount > failures.Count && failures.Count > 0)
        {
            message.AppendLine($"Additional error details are available in the backend log ({errorCount:N0} total).");
        }

        var fileName = context is null ? "Archive import" : Path.GetFileName(context.Path);
        var severity = status switch
        {
            "done" => InfoBarSeverity.Success,
            "canceled" => InfoBarSeverity.Warning,
            _ => InfoBarSeverity.Error
        };
        var title = status switch
        {
            "done" => $"Import complete: {fileName}",
            "canceled" => $"Import canceled: {fileName}",
            _ => $"Import failed: {fileName}"
        };

        Action? retry = null;
        if (status == "failed" && context is not null)
        {
            retry = () => StartArchiveImport(context);
        }
        ShowInfo(title, message.ToString().TrimEnd(), severity, actionLabel: retry is null ? null : "Retry import", action: retry);
    }
}
