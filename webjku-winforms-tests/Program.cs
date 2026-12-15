using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Net.Http;
using System.Threading.Tasks;
using System.Text;
using System.Web.Script.Serialization;
using System.Windows.Forms;
using WebJku;

namespace WebJku.Tests
{
    internal static class Program
    {
        [STAThread]
        private static int Main(string[] args)
        {
            // Older dotnet run invocations forward this unrecognized CLI option.
            args = args.Where(arg => arg != "--nologo").ToArray();
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            var root = Path.Combine(Path.GetTempPath(), "webjku-tests-" + Guid.NewGuid().ToString("N"));
            try
            {
                Directory.CreateDirectory(root);
                var store = new JsonStore(root);
                Assert(store.Port == 32147, "default port");
                Assert(store.OwnerToken.Length >= 20, "default owner token");
                Assert(store.WorkProfile == "balanced", "default work profile");
                Assert(!store.HasExtensionSettings && store.Extensions.Matches(new ExtensionSettings()),
                    "legacy configuration keeps compact and both control features disabled by default");

                var oauthState = Path.Combine(root, "webjk.oauth.json");
                File.WriteAllText(oauthState, "{\"marker\":\"keep\"}\n", new UTF8Encoding(false));
                var oldToken = store.OwnerToken;
                var newToken = store.RotateOwnerToken();
                Assert(oldToken != newToken, "owner token rotation");
                Assert(File.ReadAllText(oauthState, Encoding.UTF8).Contains("keep"), "OAuth state preservation");

                store.SetPort(43210);
                store.SetAutostart(true);
                store.SetWorkProfile("fast");
                var reloaded = new JsonStore(root);
                Assert(reloaded.Port == 43210, "persisted port");
                Assert(reloaded.Autostart, "persisted autostart");
                Assert(reloaded.WorkProfile == "fast", "persisted work profile");
                Assert(reloaded.OwnerToken == newToken, "persisted owner token");
                var allowedPath = Path.Combine(root, "allowed");
                Directory.CreateDirectory(allowedPath);
                store.SetPathRules(new[]
                {
                    new PathAccessRule { Path = allowedPath, Read = true, Write = false },
                    new PathAccessRule { Path = root, Read = false, Write = false }
                });
                var pathRules = new JsonStore(root).GetPathRules();
                Assert(pathRules.Length == 2 && pathRules[0].Read && !pathRules[0].Write &&
                    !pathRules[1].Read && !pathRules[1].Write, "path rules preserve independent read/write and explicit deny");
                reloaded.SetPort(43211);
                store.SetWorkProfile("safe");
                var merged = new JsonStore(root);
                Assert(merged.Port == 43211 && merged.WorkProfile == "safe" && merged.GetPathRules().Length == 2,
                    "config writes merge latest disk values without reverting other instance changes");
                var extensions = new ExtensionSettings { ToolMode = "full", DesktopControl = true, BrowserControl = true, SystemControl = true };
                store.SetExtensions(extensions);
                var extended = new JsonStore(root);
                Assert(extended.HasExtensionSettings && extended.Extensions.Matches(extensions) &&
                    extended.Port == 43211 && extended.OwnerToken == newToken && extended.GetPathRules().Length == 2 &&
                    extended.WorkProfile == "safe" && extended.Autostart, "extension settings persist and preserve all existing settings");
                reloaded.SetWorkProfile("balanced");
                Assert(new JsonStore(root).Extensions.Matches(extensions), "legacy config setter preserves extension settings");
                extended.SetExtensions(new ExtensionSettings());
                var disabled = new JsonStore(root);
                Assert(disabled.HasExtensionSettings && disabled.Extensions.Matches(new ExtensionSettings()),
                    "explicit disable is persisted rather than removed, including default tool mode");
                bool invalidModeRejected = false;
                try { disabled.SetExtensions(new ExtensionSettings { ToolMode = "invalid" }); }
                catch (ArgumentOutOfRangeException) { invalidModeRejected = true; }
                Assert(invalidModeRejected && new JsonStore(root).Extensions.Matches(new ExtensionSettings()),
                    "invalid tool mode rejected without modifying saved settings");
                var brokenDir = Path.Combine(root, "damaged-config");
                Directory.CreateDirectory(brokenDir);
                var damaged = Path.Combine(brokenDir, "webjk.config.json");
                File.WriteAllText(damaged, "{broken");
                try { new JsonStore(brokenDir); throw new InvalidOperationException("damaged config accepted"); }
                catch (ArgumentException) { }
                Assert(File.ReadAllText(damaged) == "{broken", "damaged config preserved");
                var unsupported = "{\"version\":99}";
                File.WriteAllText(damaged, unsupported);
                ExpectUpdateFailure(() => new JsonStore(brokenDir));
                Assert(File.ReadAllText(damaged) == unsupported, "future config version preserved");
                Assert(!Directory.GetFiles(root, "*.tmp").Any(), "atomic-save temporary cleanup");

                var serializer = new JavaScriptSerializer();
                Assert(serializer.DeserializeObject(File.ReadAllText(reloaded.ConfigPath, Encoding.UTF8)) != null,
                    "valid config JSON");
                var compactAuthority = AuthorityResources.Load("compact");
                var fullAuthority = AuthorityResources.Load("full");
                Assert(compactAuthority.Contains("open_workspace") &&
                    !compactAuthority.Contains("project_instructions"), "compact authority resource");
                Assert(fullAuthority.Contains("start_process"), "full authority resource");
                Assert(compactAuthority.Length <= 4000 && fullAuthority.Length <= 4000,
                    "bounded concise authority resources");
                Assert(compactAuthority.Split(new[] { "## Compact mode" }, StringSplitOptions.None)[0] ==
                    fullAuthority.Split(new[] { "## Full mode" }, StringSplitOptions.None)[0],
                    "same common operating guidance in both modes");
                Assert(compactAuthority.Contains("external or hosted AI models") &&
                    fullAuthority.Contains("external or hosted AI models"), "local OCR and translation policy");
                Assert(compactAuthority.Contains("save them to explicit local file paths") &&
                    fullAuthority.Contains("save them to explicit local file paths"), "local binary artifact policy");
                Assert(compactAuthority.Contains("Use translation_batch only") &&
                    compactAuthority.Contains("Use translation_review_batch only") &&
                    fullAuthority.Contains("commit_next repeatedly"), "translation workflow routing policy");
                Assert(compactAuthority.Contains("open_workspace") &&
                    compactAuthority.Contains("next_output_cursor") &&
                    compactAuthority.Contains("undo_edit"), "lightweight long-work policy");
                Assert(MainForm.MainTabTitles().SequenceEqual(new[]
                {
                    "채팅 세션", "접속 기록", "오류 진단", "접근 제한", "부가 기능", "권위 문서"
                }), "extension settings added without changing existing page order; authority is last");
                Assert(Enumerable.Range(0, 4).All(MainForm.PageShowsServerMenu) &&
                    !MainForm.PageShowsServerMenu(4) && !MainForm.PageShowsServerMenu(5),
                    "extensions and authority use the full content area");
                var sessionRow = new System.Collections.Generic.Dictionary<string, object>
                {
                    ["label"] = "채팅 1",
                    ["browser_title"] = "실제 ChatGPT 제목"
                };
                Assert(MainForm.SessionDisplayName(sessionRow) == "실제 ChatGPT 제목",
                    "browser title overrides generated chat label");
                sessionRow["browser_title"] = "";
                Assert(MainForm.SessionDisplayName(sessionRow) == "채팅 1",
                    "generated chat label remains fallback");
                var summaryState = new System.Collections.Generic.Dictionary<string, object>
                {
                    ["active_mcp_sse_connections"] = 1,
                    ["mcp_session_records"] = 3,
                    ["active_chat_sessions"] = 0,
                    ["diagnostic_errors"] = 0,
                    ["diagnostic_warnings"] = 2,
                    ["work_profile"] = "balanced"
                };
                var stateSummary = MainForm.StateSummary(summaryState);
                Assert(!stateSummary.Contains("MCP") && stateSummary.Contains("채팅 0") &&
                    stateSummary.Contains("균형"), "status summary hides MCP session pressure");
                Assert(MainForm.DefaultWindowHeight == 800 && MainForm.MinimumWindowHeight == 800,
                    "default and minimum window heights stay at 800 pixels");
                Assert(MainForm.NewAccessRuleAllowsRead && MainForm.NewAccessRuleAllowsWrite,
                    "new access rules start with read and write allowed");
                Assert(MainForm.ButtonWidthFor("저장 및 서버 재시작") > MainForm.ButtonWidthFor("복사") &&
                    MainForm.ButtonWidthFor("저장 및 서버 재시작") >= 140,
                    "long path button labels receive enough width");
                Assert(MainForm.WorkProfileIndex("fast") == 0 && MainForm.WorkProfileIndex("balanced") == 1 &&
                    MainForm.WorkProfileIndex("safe") == 2, "work profile UI mapping");
                var profileHelp = MainForm.WorkProfileHelpText();
                Assert(profileHelp.Contains("속도 우선") && profileHelp.Contains("균형") &&
                    profileHelp.Contains("안정성 우선") && profileHelp.Contains("원자적 저장"),
                    "work profile tooltip explains every mode and retained safety");
                var oauthRefreshHelp = MainForm.OAuthRefreshHelpText();
                Assert(oauthRefreshHelp.Contains("서버 재시작") && oauthRefreshHelp.Contains("다음 연결 승인") &&
                    oauthRefreshHelp.Contains("접속 토큰은 유지"),
                    "OAuth refresh tooltip explains required follow-up and existing-token behavior");
                Assert(MainForm.MeasureOAuthRefreshToolTipHeight(540) > 316,
                    "OAuth refresh tooltip grows to fit wrapped text");
                Assert(profileHelp.Contains("균형 · 권장") && profileHelp.Contains("기본 48,000자") &&
                    profileHelp.Contains("동시 4개") && profileHelp.Contains("AGENTS.md"),
                    "work profile tooltip keeps detailed structured guidance");

                var csvRows = new[]
                {
                    new[] { "2026-08-23 17:00:00", "오류", "MCP 도구", "search_files", "쉼표, \"따옴표\"\r\n다음 줄" }
                };
                var csv = DiagnosticCsv.Render(csvRows);
                Assert(csv.StartsWith("시각,수준,출처,작업,내용\r\n"), "CSV header");
                Assert(csv.Contains("\"쉼표, \"\"따옴표\"\"\r\n다음 줄\""), "CSV escaping");
                var reportPath = Path.Combine(root, "diagnostics.csv");
                DiagnosticCsv.Save(reportPath, csvRows);
                DiagnosticCsv.Save(reportPath, csvRows);
                var reportBytes = File.ReadAllBytes(reportPath);
                Assert(reportBytes.Length >= 3 && reportBytes[0] == 0xef && reportBytes[1] == 0xbb && reportBytes[2] == 0xbf,
                    "CSV UTF-8 BOM");
                Assert(!Directory.GetFiles(root, "diagnostics.csv.*.tmp").Any(), "CSV temporary cleanup");
                Assert(TrayWindowPolicy.ShouldHide(CloseReason.UserClosing, false), "user close hides to tray");
                Assert(!TrayWindowPolicy.ShouldHide(CloseReason.UserClosing, true), "tray exit closes UI");
                Assert(!TrayWindowPolicy.ShouldHide(CloseReason.WindowsShutDown, false), "Windows shutdown closes UI");

                VerifyStableRows();
                VerifyUpdateButton();
                VerifyDashboardLayout(root);
                VerifyDiagnosticRevision();
                Assert(MainForm.RunningVersionTitle() == "🍪  v" + typeof(MainForm).Assembly.GetName().Version.ToString(3),
                    "title shows actual loaded UI version");
                VerifyUpdater(root);
                VerifyAutomaticRestart(root);
                if (args.Length != 0)
                {
                    Assert(args.Length == 3 && args[0] == "--actual-update", "actual update test arguments");
                    VerifyActualRestart(root, args[1], args[2]).GetAwaiter().GetResult();
                }
                Console.WriteLine("WebJku WinForms tests passed");
                return 0;
            }
            catch (Exception exc)
            {
                Console.Error.WriteLine(exc);
                return 1;
            }
            finally
            {
                try { if (Directory.Exists(root)) Directory.Delete(root, true); } catch { }
            }
        }

        private static void VerifyStableRows()
        {
            using (var grid = new DataGridView { AllowUserToAddRows = false, SelectionMode = DataGridViewSelectionMode.FullRowSelect, ReadOnly = true })
            {
                grid.Columns.Add("id", "id");
                grid.Columns.Add("value", "value");
                Func<int, string, System.Collections.Generic.KeyValuePair<string, object[]>[]> rows = (count, value) =>
                    Enumerable.Range(0, count).Select(i => new System.Collections.Generic.KeyValuePair<string, object[]>("key-" + i, new object[] { i, value })).ToArray();
                MainForm.ReplaceStableRows(grid, rows(20, "old"));
                grid.ClearSelection();
                var row = grid.Rows[5];
                row.Selected = true;
                MainForm.ReplaceStableRows(grid, rows(20, "changed"));
                Assert(object.ReferenceEquals(row, grid.Rows[5]) && row.Selected && (string)row.Cells[1].Value == "changed", "stable row identity and selection");
                MainForm.ReplaceStableRows(grid, rows(22, "new"));
                Assert(grid.Rows.Count == 22 && object.ReferenceEquals(row, grid.Rows[5]), "tail append");
                MainForm.ReplaceStableRows(grid, rows(19, "new"));
                Assert(grid.Rows.Count == 19 && object.ReferenceEquals(row, grid.Rows[5]), "tail removal");
                grid.CurrentCell = grid.Rows[5].Cells[0];
                grid.Rows[5].Selected = true;
                MainForm.ReplaceStableRows(grid, rows(19, "new").Reverse());
                Assert(grid.CurrentRow != null && (string)grid.CurrentRow.Tag == "key-5" &&
                    grid.CurrentRow.Selected, "retain selected record on diagnostic reorder");
                Assert((int)grid.Rows[0].Cells[0].Value == 18, "reorder falls back without stale cells");
                MainForm.ReplaceStableRows(grid, Enumerable.Empty<System.Collections.Generic.KeyValuePair<string, object[]>>());
                Assert(grid.Rows.Count == 0, "disconnect clears all rows");
                // Replay many polling cycles, including temporary outage,
                // reordered results, and selected-row changes. This is a
                // UI fixture stress test, not an unattended desktop soak.
                for (int cycle = 0; cycle < 1500; cycle++)
                {
                    int count = cycle % 11 == 0 ? 0 : 15 + cycle % 21;
                    var value = cycle.ToString(System.Globalization.CultureInfo.InvariantCulture);
                    var next = rows(count, value);
                    if ((cycle & 1) != 0) Array.Reverse(next);
                    MainForm.ReplaceStableRows(grid, next);
                    Assert(grid.Rows.Count == count, "polling row count " + cycle);
                    for (int i = 0; i < count; i++)
                        Assert((string)grid.Rows[i].Tag == next[i].Key &&
                            (string)grid.Rows[i].Cells[1].Value == value, "polling row content " + cycle);
                    if (count > 0 && cycle % 7 == 0)
                        grid.CurrentCell = grid.Rows[count / 2].Cells[0];
                }
                Console.WriteLine("UI stable row polling PASS: 1500 update/reorder/disconnect cycles");
            }
        }

        private static void VerifyDiagnosticRevision()
        {
            var cache = new DiagnosticRevisionCache();
            string first = new string('a', 32) + "-" + new string('0', 16);
            string second = new string('b', 32) + "-" + new string('0', 16);
            var rows = new object[] { new Dictionary<string, object> { ["event_id"] = 1 } };
            var full = new Dictionary<string, object> { ["diagnostic_revision"] = first, ["diagnostic_events"] = rows };
            Assert(cache.RequestRevision(32147) == null && cache.Merge(32147, null, full), "first diagnostics response");
            Assert(cache.RequestRevision(32147) == first, "conditional diagnostics revision");
            var same = new Dictionary<string, object> { ["diagnostic_revision"] = first };
            Assert(cache.Merge(32147, first, same) && ReferenceEquals(rows, same["diagnostic_events"]), "unchanged diagnostics reuse row identity");
            var stale = new Dictionary<string, object> { ["diagnostic_revision"] = second };
            Assert(!cache.Merge(32147, first, stale), "mismatching epoch cannot reuse old rows");
            cache.Clear();
            Assert(!cache.Merge(32147, first, same.Where(p => p.Key != "diagnostic_events").ToDictionary(p => p.Key, p => p.Value)), "clear invalidates cache");
            Assert(cache.Merge(32147, null, full) && cache.RequestRevision(32148) == null, "port change invalidates cache");
            var legacy = new Dictionary<string, object> { ["diagnostic_events"] = rows };
            Assert(cache.Merge(32147, null, legacy) && cache.RequestRevision(32147) == null, "legacy server receives full requests");
        }

        private static void VerifyUpdateButton()
        {
            int clicks = 0;
            var buttons = new FlowLayoutPanel { Dock = DockStyle.Fill, WrapContents = false, Margin = new Padding(0) };
            foreach (var text in new[] { "시작", "중지", "재시작" })
                buttons.Controls.Add(new Button { Text = text, Size = new System.Drawing.Size(MainForm.ButtonWidthFor(text), 32) });
            buttons.Controls.Add(new Panel { Size = new System.Drawing.Size(112, 32) });
            var autostart = new CheckBox { Text = "윈도우 시작 시 서버 자동 실행", AutoSize = true, Margin = new Padding(6, 7, 0, 0) };
            buttons.Controls.Add(autostart);
            Button update;
            using (var commands = MainForm.BuildServerCommandRow(buttons, (sender, args) => clicks++, out update))
            {
                commands.Font = new System.Drawing.Font("맑은 고딕", 9F);
                foreach (int width in new[] { 652, 752, 1052 })
                {
                    commands.Size = new System.Drawing.Size(width, 38);
                    commands.PerformLayout();
                    buttons.PerformLayout();
                    Assert(commands.GetColumn(update) == 1 && commands.GetColumn(buttons) == 0 &&
                        update.Name == "updateButton" && update.AccessibleName == "업데이트 확인" &&
                        update.Right == width - 3 && update.Left >= buttons.Right &&
                        autostart.Right <= buttons.Width && update.Bottom <= commands.Height,
                        "update button right aligns under Copy without clipping startup checkbox: " + width);
                }
                update.PerformClick();
                Assert(clicks == 1, "update button invokes manual update handler");
                update.Enabled = false;
                update.PerformClick();
                Assert(clicks == 1, "disabled update button suppresses duplicate clicks");
                update.Enabled = true;
                update.PerformClick();
                Assert(clicks == 2, "update button is usable again");
            }
            Console.WriteLine("Update button tests passed");
        }

        private static T DashboardField<T>(MainForm form, string name)
        {
            return (T)typeof(MainForm).GetField(name, System.Reflection.BindingFlags.Instance |
                System.Reflection.BindingFlags.NonPublic).GetValue(form);
        }

        private static void DashboardCall(MainForm form, string method, params object[] args)
        {
            typeof(MainForm).GetMethod(method, System.Reflection.BindingFlags.Instance |
                System.Reflection.BindingFlags.NonPublic).Invoke(form, args);
        }

        private static IEnumerable<Control> AllChildren(Control parent)
        {
            foreach (Control child in parent.Controls)
            {
                yield return child;
                foreach (var nested in AllChildren(child)) yield return nested;
            }
        }

        private static void RecordGeometry(Control control, string key, List<string> rows)
        {
            rows.Add(key + "|" + control.GetType().Name + "|" + control.Name + "|" +
                control.Bounds + "|" + control.Margin + "|" + control.Padding + "|" + control.Visible);
            var grid = control as DataGridView;
            if (grid != null)
                rows.Add(key + "|grid|" + grid.ColumnHeadersVisible + "|" + grid.ColumnHeadersHeight + "|" +
                    grid.RowTemplate.Height + "|" + string.Join(",", grid.Columns.Cast<DataGridViewColumn>()
                        .Select(c => c.HeaderText + ":" + c.Width + ":" + c.Visible)));
            for (int i = 0; i < control.Controls.Count; i++)
                RecordGeometry(control.Controls[i], key + "/" + i, rows);
        }

        private static void VerifyDashboardLayout(string root)
        {
            var oldData = Environment.GetEnvironmentVariable("WEBJK_DATA_DIR");
            var data = Path.Combine(root, "dashboard-fixture");
            Environment.SetEnvironmentVariable("WEBJK_DATA_DIR", data);
            try
            {
                var fixtureConfig = new JsonStore(data);
                fixtureConfig.SetExtensions(new ExtensionSettings { ToolMode = "full", BrowserControl = true, SystemControl = true });
                using (var form = new MainForm(false))
                {
                    form.StartPosition = FormStartPosition.Manual;
                    form.Location = new System.Drawing.Point(-30000, -30000);
                    form.ShowInTaskbar = false;
                    form.Show();
                    try
                    {
                        var pages = DashboardField<Panel[]>(form, "_pages");
                        var nav = DashboardField<List<Button>>(form, "_navigationButtons");
                        var update = DashboardField<Button>(form, "_updateButton");
                        var server = DashboardField<Control>(form, "_serverCard");
                        var metrics = DashboardField<Control>(form, "_metricStrip");
                        var values = DashboardField<Label[]>(form, "_metricValues");
                        var auto = DashboardField<CheckBox>(form, "_autostart");
                        var endpoint = DashboardField<TextBox>(form, "_endpoint");
                        var token = DashboardField<TextBox>(form, "_ownerToken");
                        var state = new Dictionary<string, object> {
                            ["active_chat_sessions"] = 3, ["diagnostic_errors"] = 2, ["diagnostic_warnings"] = 18,
                            ["work_profile"] = "balanced", ["tool_mode"] = "compact",
                            ["version"] = "0.9.43", ["tool_count"] = 24,
                            ["extension_settings_supported"] = true,
                            ["desktop_control_enabled"] = false, ["browser_control_enabled"] = false, ["system_control_enabled"] = false,
                            ["conpty_available"] = true,
                            ["extension_capabilities"] = new Dictionary<string, object> {
                                ["task_plan"] = true, ["syntax_cache"] = true, ["inspect_document"] = true,
                                ["resumable_copy"] = true, ["document_operations"] = true, ["project_review"] = true
                            },
                            ["interrupted_transfer"] = new Dictionary<string, object> { ["pending"] = true, ["active"] = false }
                        };
                        DashboardCall(form, "UpdateExtensionStatus", state);
                        var mode = DashboardField<ComboBox>(form, "_extensionToolMode");
                        var desktop = DashboardField<CheckBox>(form, "_extensionDesktop");
                        var browser = DashboardField<CheckBox>(form, "_extensionBrowser");
                        var system = DashboardField<CheckBox>(form, "_extensionSystem");
                        var extensionStatuses = DashboardField<Dictionary<string, Label>>(form, "_extensionStatuses");
                        var extensionNotice = DashboardField<Label>(form, "_extensionNotice");
                        Assert(mode.SelectedIndex == 1 && !desktop.Checked && browser.Checked && system.Checked,
                            "extension controls display saved settings, not runtime values");
                        Assert(extensionStatuses["browser_control"].Text == "꺼짐" &&
                            extensionStatuses["resumable_copy"].Text == "복구 대기" &&
                            extensionStatuses["inspect_document"].Text == "사용 가능" &&
                            extensionStatuses["document_operations"].Text == "사용 가능" &&
                            extensionStatuses["project_review"].Text == "사용 가능" &&
                            extensionStatuses["system_control"].Text == "꺼짐" &&
                            extensionNotice.Text.Contains("다릅니다"), "runtime status and pending restart are distinct");
                        DashboardCall(form, "UpdateExtensionStatus", new object[] { null });
                        Assert(extensionStatuses.Values.All(v => v.Text == "확인 불가"),
                            "offline extensions do not fabricate availability");
                        DashboardCall(form, "UpdateExtensionStatus", state);
                        DashboardCall(form, "UpdateDashboard", state);
                        DashboardCall(form, "SetStatus", "running");
                        Assert(values[0].Text == "3" && values[1].Text == "2" && values[2].Text == "18",
                            "dashboard metrics use server state");
                        DashboardCall(form, "UpdateDashboard", new object[] { null });
                        Assert(values.All(x => x.Text == "—"), "disconnected metrics must not report invented zero counts");
                        DashboardCall(form, "UpdateDashboard", state);
                        string previewDir = Environment.GetEnvironmentVariable("WEBJK_UI_PREVIEW_DIR");
                        if (!string.IsNullOrWhiteSpace(previewDir)) Directory.CreateDirectory(previewDir);

                        // All data in this fixture is synthetic, never a live token or user session.
                        var sessions = DashboardField<DataGridView>(form, "_sessions");
                        var connections = DashboardField<DataGridView>(form, "_connections");
                        var diagnostics = DashboardField<DataGridView>(form, "_diagnostics");
                        var rules = DashboardField<DataGridView>(form, "_pathRules");
                        Assert(pages.Length == 6 && nav.Count == 6, "six pages including extension settings");
                        Assert(DashboardTheme.Header == DashboardTheme.HeaderBrand &&
                            DashboardTheme.SidebarActive.ToArgb() == System.Drawing.Color.FromArgb(43, 52, 62).ToArgb() &&
                            DashboardTheme.GridAlternate == DashboardTheme.GridSurface,
                            "Fluent reference palette and unified title bar");
                        Assert(nav.All(b => b.Height == 44), "Fluent reference navigation height");
                        Assert(DashboardField<ComboBox>(form, "_workProfile") is FluentComboBox &&
                            DashboardField<CheckBox>(form, "_autostart") is FluentCheckBox &&
                            new[] { sessions, connections, diagnostics, rules }.All(g => g is FluentDataGridView),
                            "Fluent appearance preserves native input and grid controls");
                        Assert(form.BackColor == DashboardTheme.Canvas && form.ForeColor == DashboardTheme.Ink &&
                            endpoint.ForeColor == DashboardTheme.Ink && token.ForeColor == DashboardTheme.Ink,
                            "dark theme input foreground and background are explicit");
                        Assert(new[] { sessions, connections, diagnostics, rules }.All(g =>
                            g.BackgroundColor == DashboardTheme.GridSurface &&
                            g.DefaultCellStyle.ForeColor == DashboardTheme.Ink &&
                            g.DefaultCellStyle.SelectionForeColor == DashboardTheme.Ink &&
                            g.DefaultCellStyle.SelectionBackColor == DashboardTheme.GridSelection),
                            "dark theme tables and selected rows preserve legibility");
                        Assert(new[] { sessions, connections, diagnostics, rules }.All(g =>
                            g.ColumnHeadersVisible && g.Columns.Cast<DataGridViewColumn>().All(c => c.Visible)),
                            "original full tables are the default; no split detail view");
                        Assert(sessions.Columns.Count == 10 && connections.Columns.Count == 6 &&
                            diagnostics.Columns.Count == 5 && rules.Columns.Count == 3 && !rules.ReadOnly,
                            "all original table columns and permissions are preserved");
                        var geometry = new List<string>();
                        foreach (int width in new[] { 900, 1120, 1440 })
                        {
                            form.ClientSize = new System.Drawing.Size(width, 800);
                            foreach (int page in Enumerable.Range(0, 6))
                            {
                                nav[page].PerformClick();
                                form.PerformLayout();
                                Application.DoEvents();
                                bool shared = MainForm.PageShowsServerMenu(page);
                                Assert(shared == (page < 4), "original shared server controls and authority behavior");
                                Assert(server.Visible == shared && metrics.Visible == shared && update.Visible == shared,
                                    "server card and metrics share page visibility: " + page);
                                Assert(pages[page].Visible && pages.Where((p,i) => i != page).All(p => !p.Visible),
                                    "exactly one page visible");
                                if (page == 4)
                                {
                                    Assert(mode.Visible && desktop.Visible && browser.Visible && system.Visible && mode.Width > 120 &&
                                        desktop.Width > 180 && browser.Width > 180 && system.Width > 180,
                                        "extension input controls visible and usable at " + width);
                                    Assert(extensionStatuses.Count == 10 && extensionStatuses.Values.All(v => v.Visible &&
                                        v.Width >= 100 && v.Height >= v.Font.Height), "all ten runtime statuses laid out at " + width);
                                    var extensionScroll = (Panel)extensionStatuses["conpty"].Parent.Parent;
                                    extensionScroll.ScrollControlIntoView(extensionStatuses["conpty"]);
                                    Assert(extensionScroll.ClientRectangle.Contains(extensionScroll.RectangleToClient(
                                        extensionStatuses["conpty"].RectangleToScreen(extensionStatuses["conpty"].ClientRectangle))),
                                        "last runtime status reachable at " + width);
                                    extensionScroll.AutoScrollPosition = System.Drawing.Point.Empty;
                                    Assert(DashboardField<Button>(form, "_extensionApply").Visible &&
                                        DashboardField<Button>(form, "_extensionSave").Visible, "extension save and safe restart actions visible");
                                }
                                Assert(nav.OfType<DashboardButton>().Count(b => b.Selected) == 1 &&
                                    ((DashboardButton)nav[page]).Selected, "single selected navigation");
                                if (shared)
                                {
                                    Assert(update.Right <= update.Parent.ClientSize.Width &&
                                        update.Bottom <= update.Parent.ClientSize.Height &&
                                        auto.Right <= auto.Parent.ClientSize.Width &&
                                        auto.Bottom <= auto.Parent.ClientSize.Height,
                                        "server commands and startup checkbox fit " + width + " / " + page +
                                        " update=" + update.Bounds + " row=" + update.Parent.ClientSize +
                                        " startup=" + auto.Bounds + " flow=" + auto.Parent.ClientSize);
                                    Assert(endpoint.Width >= 100 && token.Width >= 100 && token.UseSystemPasswordChar &&
                                        endpoint.ReadOnly && token.ReadOnly, "input fields fit and token is masked");
                                    var copy = AllChildren(server).OfType<Button>().Where(b => b.Text == "복사").ToArray();
                                    foreach (var button in AllChildren(server).OfType<Button>().Where(b => b.Visible))
                                        Assert(button.Top >= 0 && button.Bottom <= button.Parent.ClientSize.Height,
                                            "connection action is not clipped: " + button.Text);
                                    Assert(copy.Length == 2 && copy.All(b => Math.Abs(b.PointToScreen(new System.Drawing.Point(b.Width,0)).X -
                                        update.PointToScreen(new System.Drawing.Point(update.Width,0)).X) <= 2),
                                        "update right edge aligns with both Copy actions");
                                }
                                foreach (var button in AllChildren(pages[page]).OfType<Button>().Where(b => b.Visible))
                                    Assert(button.Right <= button.Parent.ClientSize.Width && button.Bottom <= button.Parent.ClientSize.Height,
                                        "page action fits " + width + " / " + page + ": " + button.Text);
                                Assert(pages[page].Width > 500 && pages[page].Height > 250,
                                    "page remains usable " + width + " / " + page);
                                var description = DashboardField<Label>(form, "_pageDescription");
                                Assert(description.Height >= description.Font.Height &&
                                    description.Bottom <= description.Parent.ClientSize.Height &&
                                    description.Parent.Bottom <= description.Parent.Parent.ClientSize.Height,
                                    "page description fits its header");
                                if (shared)
                                    foreach (var value in values)
                                    {
                                        Assert(value.Height >= value.Font.Height && value.Bottom <= value.Parent.ClientSize.Height,
                                            "metric value fits its card: " + value.AccessibleName + " " + value.Bounds);
                                        var card = value.Parent.Parent;
                                        Assert(card.Bottom <= metrics.ClientSize.Height && value.Parent.Bottom <= card.ClientSize.Height,
                                            "whole metric card fits shared strip");
                                    }

                                if (!string.IsNullOrWhiteSpace(previewDir))
                                    RecordGeometry(form, width + "/" + page, geometry);

                                if (width == 1120 && !string.IsNullOrWhiteSpace(previewDir))
                                {
                                    if (page == 0)
                                    {
                                        sessions.Rows.Add("웹쫀쿠 개발", "작업 중", "…a12b34c56d78", "로컬", "2026-12-14 09:15:00", "2026-12-14 11:26:32", 128, "read_text_files", "성공 · 4,829자", "ChatGPT");
                                        sessions.Rows.Add("프로젝트 검토", "최근 활동", "…b12c34d56e78", "로컬", "2026-12-14 10:20:00", "2026-12-14 11:24:20", 42, "search_files", "성공 · 716자", "ChatGPT");
                                        sessions.Rows.Add("파일 정리", "대기", "…c12d34e56f78", "로컬", "2026-12-14 08:03:00", "2026-12-14 10:58:12", 16, "workflow_inspect", "성공 · 1,240자", "ChatGPT");
                                        sessions.ClearSelection();
                                    }
                                    if (page == 1)
                                    {
                                        connections.Rows.Add("127.0.0.1", "예", "2026-12-14 09:15:00", "2026-12-14 11:26:32", 128, "ChatGPT");
                                        connections.Rows.Add("127.0.0.1", "아니오", "2026-12-14 08:03:00", "2026-12-14 10:58:12", 16, "Local MCP client");
                                        connections.ClearSelection();
                                    }
                                    if (page == 2)
                                    {
                                        diagnostics.Rows.Add("2026-12-14 11:24:20", "경고", "MCP 도구", "apply_patch", "패치 문맥을 다시 확인해 주세요.");
                                        diagnostics.Rows.Add("2026-12-14 11:15:11", "오류", "MCP 도구", "search_files", "격리된 예시 오류");
                                        diagnostics.Rows.Add("2026-12-14 10:58:12", "정보", "서버", "startup", "서버를 시작했습니다.");
                                        diagnostics.ClearSelection();
                                    }
                                    if (page == 3)
                                    {
                                        rules.Rows.Add(@"D:\Example\Projects", true, true);
                                        rules.Rows.Add(@"D:\Example\Protected", true, false);
                                        rules.ClearSelection();
                                    }
                                    using (var bitmap = new System.Drawing.Bitmap(form.ClientSize.Width, form.ClientSize.Height))
                                    {
                                        form.DrawToBitmap(bitmap, new System.Drawing.Rectangle(System.Drawing.Point.Empty, bitmap.Size));
                                        bitmap.Save(Path.Combine(previewDir, "page-" + page + ".png"), System.Drawing.Imaging.ImageFormat.Png);
                                    }
                                }
                            }
                        }
                        if (!string.IsNullOrWhiteSpace(previewDir))
                            File.WriteAllLines(Path.Combine(previewDir, "layout.txt"), geometry);
                        // Do not touch the live service, settings, or startup registry.
                    }
                    finally
                    {
                        typeof(MainForm).GetField("_exitRequested", System.Reflection.BindingFlags.Instance |
                            System.Reflection.BindingFlags.NonPublic).SetValue(form, true);
                        form.Close();
                    }
                }
            }
            finally { Environment.SetEnvironmentVariable("WEBJK_DATA_DIR", oldData); }
            Console.WriteLine("Dashboard layout tests passed (6 pages, 3 window sizes, extension settings/status synthetic fixture)");
        }

        private static void VerifyAutomaticRestart(string root)
        {
            var old = new Version(0, 9, 16);
            var next = new Version(0, 9, 17);
            var health = new Dictionary<string, object> {
                ["ok"] = true, ["name"] = "wejksv", ["running_processes"] = 0,
                ["active_mcp_sse_connections"] = 1, ["mcp_session_records"] = 1,
                ["session_pressure"] = new Dictionary<string, object> { ["active_calls"] = 0, ["live_sse"] = 1, ["records"] = 1 }
            };
            Assert(!ServerController.UpdateServerIsIdle(health), "idle live SSE blocks restart");
            Assert(ServerController.UpdateServerIsIdle(health, true), "confirmed maintenance permits idle live SSE");
            health["active_mcp_sse_connections"] = 0;
            var pressure = (Dictionary<string, object>)health["session_pressure"];
            pressure["live_sse"] = 0;
            Assert(!ServerController.UpdateServerIsIdle(health), "detached session blocks restart");
            Assert(ServerController.UpdateServerIsIdle(health, true), "confirmed maintenance permits detached idle session");
            health["mcp_session_records"] = 0;
            pressure["records"] = 0;
            Assert(ServerController.UpdateServerIsIdle(health), "no session or work permits restart");
            health["running_processes"] = 1;
            Assert(!ServerController.UpdateServerIsIdle(health), "active process blocks shutdown");
            Assert(!ServerController.UpdateServerIsIdle(health, true), "confirmed maintenance never interrupts active process");
            health["running_processes"] = 0;
            ((Dictionary<string, object>)health["session_pressure"])["active_calls"] = 1;
            Assert(!ServerController.UpdateServerIsIdle(health), "active MCP call blocks shutdown");
            Assert(!ServerController.UpdateServerIsIdle(health, true), "confirmed maintenance never interrupts active call");
            pressure["active_calls"] = 0;
            pressure["records"] = null;
            ExpectUpdateFailure(() => ServerController.UpdateServerIsIdle(health));
            health.Remove("session_pressure");
            ExpectUpdateFailure(() => ServerController.UpdateServerIsIdle(health));

            var steps = new List<string>();
            var dir = Path.Combine(root, "activation");
            Directory.CreateDirectory(dir);
            var file = Path.Combine(dir, "server");
            var staged = Path.Combine(dir, "new");
            var backup = Path.Combine(dir, "old");
            File.WriteAllBytes(file, new byte[] { 1 });
            File.WriteAllBytes(staged, new byte[] { 2 });
            var item = new ReleaseUpdater.Item { Destination = file, Staged = staged, Backup = backup,
                BeforeHash = ReleaseUpdater.Hash(new byte[] { 1 }), AfterHash = ReleaseUpdater.Hash(new byte[] { 2 }) };
            Func<Task<ReleaseUpdater.Installation>> install = () => {
                steps.Add("install"); ReleaseUpdater.Swap(new[] { item });
                return Task.FromResult(new ReleaseUpdater.Installation { Stage = dir, Version = next, Items = new[] { item } });
            };
            ExpectUpdateFailure(() => ReleaseUpdater.ActivateAndRestartAsync(
                () => { steps.Add("stop"); return Task.FromResult(true); },
                install,
                version => {
                    steps.Add("start-" + version);
                    if (version == next) throw new IOException("injected failed launch");
                    Assert(File.ReadAllBytes(file).SequenceEqual(new byte[] { 1 }), "restored prior image before restart");
                    return Task.CompletedTask;
                }, () => Task.FromResult(true), old).GetAwaiter().GetResult());
            Assert(steps.SequenceEqual(new[] { "stop", "install", "start-" + next, "start-" + old }) &&
                File.ReadAllBytes(file).SequenceEqual(new byte[] { 1 }) && File.Exists(Path.Combine(dir, "rolled-back.txt")),
                "failed restart rolls back before restoring old server");
            steps.Clear();
            ExpectUpdateFailure(() => ReleaseUpdater.ActivateAndRestartAsync(
                () => { throw new IOException("server busy"); }, install,
                _ => { throw new InvalidOperationException("must not launch"); }, () => Task.FromResult(true), old).GetAwaiter().GetResult());
            Assert(steps.Count == 0 && File.ReadAllBytes(file).SequenceEqual(new byte[] { 1 }),
                "busy shutdown failure never changes files");
            var mutex = @"Local\webjku-test-" + Guid.NewGuid().ToString("N");
            bool relaunched = false;
            WebJku.Program.RunSingleInstance(mutex, () => true,
                () => WebJku.Program.RunSingleInstance(mutex, () => { relaunched = true; return false; },
                    () => { throw new InvalidOperationException("duplicate relaunch"); },
                    () => { throw new InvalidOperationException("old mutex was not released"); }),
                () => { throw new InvalidOperationException("test mutex unexpectedly exists"); });
            Assert(relaunched, "UI relaunch occurs after single-instance mutex release");
            Assert(ReleaseUpdater.NeedsRestart(next, old, next.ToString(3)) &&
                ReleaseUpdater.NeedsRestart(next, next, old.ToString(3)) &&
                !ReleaseUpdater.NeedsRestart(next, new Version(0, 9, 17, 0), next.ToString(3)),
                "update status distinguishes disk and running versions");
            Console.WriteLine("Automatic restart and rollback tests passed");
        }

        private static Dictionary<string, byte[]> ReadTestPackage(string path, out ReleaseUpdater.Release release)
        {
            var bytes = File.ReadAllBytes(path);
            Version version;
            using (var archive = new System.IO.Compression.ZipArchive(new MemoryStream(bytes, false)))
            using (var reader = new StreamReader(archive.GetEntry("VERSION.txt").Open(), Encoding.UTF8))
                version = Version.Parse(reader.ReadToEnd().Trim());
            release = new ReleaseUpdater.Release { Version = version, Size = bytes.Length, Hash = ReleaseUpdater.Hash(bytes) };
            return ReleaseUpdater.VerifyPackage(bytes, release);
        }

        private static async Task VerifyActualRestart(string root, string oldZip, string newZip)
        {
            var installation = Path.Combine(root, "actual-install");
            Directory.CreateDirectory(installation);
            ReleaseUpdater.Release oldRelease, newRelease;
            var beforeFiles = ReadTestPackage(oldZip, out oldRelease);
            var afterFiles = ReadTestPackage(newZip, out newRelease);
            var oldVersion = oldRelease.Version;
            var newVersion = newRelease.Version;
            Assert(newVersion > oldVersion, "actual update increases version");
            foreach (var pair in beforeFiles)
            {
                var path = Path.Combine(installation, pair.Key.Replace('/', Path.DirectorySeparatorChar));
                Directory.CreateDirectory(Path.GetDirectoryName(path));
                File.WriteAllBytes(path, pair.Value);
            }
            var store = new JsonStore(Path.Combine(root, "actual-data"));
            var listener = new System.Net.Sockets.TcpListener(System.Net.IPAddress.Loopback, 0);
            listener.Start();
            var port = ((System.Net.IPEndPoint)listener.LocalEndpoint).Port;
            listener.Stop();
            store.SetPort(port);
            var marker = Path.Combine(store.DataDirectory, "user-data.txt");
            File.WriteAllText(marker, "한글🙂");
            string server = Path.Combine(installation, "wejksv.exe"), ui = Path.Combine(installation, "webjku.exe");
            using (var controller = new ServerController(store))
            {
                try
                {
                    await controller.StartForUpdateAsync(server, oldVersion).ConfigureAwait(false);
                    var config = File.ReadAllBytes(store.ConfigPath);
                    var pidPath = Path.Combine(store.DataDirectory, "wejksv.pid");
                    var pid = Json.Number(Json.Map(Json.CreateSerializer().DeserializeObject(File.ReadAllText(pidPath))), "pid");
                    Assert(pid > 0, "actual old server PID");
                    Func<Task<ReleaseUpdater.Installation>> install =
                        () => Task.Run(() => ReleaseUpdater.InstallForRestart(ui, server, newRelease, afterFiles));
                    // A legacy server cannot atomically protect idle sessions.
                    // Explicitly stop only this known disposable fixture, with
                    // zero sessions, to verify the one-time migration/rollback.
                    Func<Task<bool>> stopOld = async () =>
                    {
                        if (oldVersion >= new Version(0, 9, 44))
                            return await controller.StopForUpdateAsync(server).ConfigureAwait(false);
                        bool refused = false;
                        try { await controller.StopForUpdateAsync(server).ConfigureAwait(false); }
                        catch (UpdateDeferredException) { refused = true; }
                        Assert(refused, "legacy server requires explicit stop, never automatic shutdown");
                        using (var http = new HttpClient(new HttpClientHandler { UseProxy = false }))
                        {
                            var origin = "http://127.0.0.1:" + port;
                            var health = Json.Map(Json.CreateSerializer().DeserializeObject(await http.GetStringAsync(origin + "/healthz").ConfigureAwait(false)));
                            Assert(ServerController.UpdateServerIsIdle(health), "isolated legacy migration has no work or sessions");
                            using (var response = await http.PostAsync(origin + "/admin/shutdown?idle=1", new ByteArrayContent(new byte[0])).ConfigureAwait(false))
                                response.EnsureSuccessStatusCode();
                        }
                        for (int attempt = 0; attempt < 100; attempt++)
                        {
                            if (await controller.ConfirmStoppedAsync(server).ConfigureAwait(false)) return true;
                            await Task.Delay(100).ConfigureAwait(false);
                        }
                        throw new IOException("isolated legacy server did not stop");
                    };
                    bool rolledBack = false;
                    try
                    {
                        await ReleaseUpdater.ActivateAndRestartAsync(
                            stopOld, install,
                            expected => expected == newVersion
                                ? Task.FromException(new IOException("injected startup failure"))
                                : controller.StartForUpdateAsync(server, expected),
                            () => controller.ConfirmStoppedAsync(server), oldVersion).ConfigureAwait(false);
                    }
                    catch (IOException error) { rolledBack = error.Message.Contains("injected startup failure"); }
                    Assert(rolledBack && ReleaseUpdater.DiskVersion(server) == oldVersion &&
                        ReleaseUpdater.DiskVersion(ui) == oldVersion, "actual rollback restores old binaries");
                    Console.WriteLine("ACTUAL ROLLBACK PASS: old server restarted after injected launch failure");
                    // A real live but idle stream must protect the old
                    // installation before file replacement.
                    using (var http = new HttpClient(new HttpClientHandler { UseProxy = false }))
                    {
                        http.Timeout = TimeSpan.FromSeconds(8);
                        string origin = "http://127.0.0.1:" + port;
                        http.DefaultRequestHeaders.Accept.ParseAdd("application/json");
                        http.DefaultRequestHeaders.Accept.ParseAdd("text/event-stream");
                        var request = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"update-test\",\"version\":\"1\"}}}";
                        using (var response = await http.PostAsync(origin + "/wjk", new StringContent(request, Encoding.UTF8, "application/json")).ConfigureAwait(false))
                        {
                            response.EnsureSuccessStatusCode();
                            http.DefaultRequestHeaders.Add("Mcp-Session-Id", response.Headers.GetValues("Mcp-Session-Id").Single());
                            http.DefaultRequestHeaders.Add("Mcp-Protocol-Version", "2025-06-18");
                        }
                        using (var response = await http.PostAsync(origin + "/wjk", new StringContent(
                            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}", Encoding.UTF8, "application/json")).ConfigureAwait(false))
                            response.EnsureSuccessStatusCode();
                        using (var stream = await http.GetAsync(origin + "/wjk", HttpCompletionOption.ResponseHeadersRead).ConfigureAwait(false))
                        {
                            stream.EnsureSuccessStatusCode();
                            var h = Json.Map(Json.CreateSerializer().DeserializeObject(await http.GetStringAsync(origin + "/healthz").ConfigureAwait(false)));
                            Assert(Json.Number(h, "active_mcp_sse_connections") == 1, "actual SSE stream attached during update");
                            bool deferred = false;
                            try
                            {
                                await ReleaseUpdater.ActivateAndRestartAsync(
                                    () => controller.StopForUpdateAsync(server), install,
                                    expected => controller.StartForUpdateAsync(server, expected),
                                    () => controller.ConfirmStoppedAsync(server), oldVersion).ConfigureAwait(false);
                            }
                            catch (UpdateDeferredException) { deferred = true; }
                            Assert(deferred && ReleaseUpdater.DiskVersion(server) == oldVersion &&
                                ReleaseUpdater.DiskVersion(ui) == oldVersion, "live session blocks update without changing files");
                            using (var response = await http.PostAsync(origin + "/wjk", new StringContent(
                                "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}", Encoding.UTF8, "application/json")).ConfigureAwait(false))
                                response.EnsureSuccessStatusCode();
                        }
                        bool reconnectDeferred = false;
                        try { await controller.StopForUpdateAsync(server).ConfigureAwait(false); }
                        catch (UpdateDeferredException) { reconnectDeferred = true; }
                        Assert(reconnectDeferred, "detached MCP session also blocks update");
                        using (var response = await http.DeleteAsync(origin + "/wjk").ConfigureAwait(false))
                            response.EnsureSuccessStatusCode();
                    }
                    await ReleaseUpdater.ActivateAndRestartAsync(
                        stopOld, install,
                        expected => controller.StartForUpdateAsync(server, expected),
                        () => controller.ConfirmStoppedAsync(server), oldVersion).ConfigureAwait(false);
                    var newPid = Json.Number(Json.Map(Json.CreateSerializer().DeserializeObject(File.ReadAllText(pidPath))), "pid");
                    Assert(newPid > 0 && newPid != pid && ReleaseUpdater.DiskVersion(ui) == newVersion &&
                        ReleaseUpdater.DiskVersion(server) == newVersion, "actual version switch and new server PID");
                    Assert(File.ReadAllBytes(store.ConfigPath).SequenceEqual(config) && File.ReadAllText(marker) == "한글🙂",
                        "actual update preserves configuration and user data");
                    Console.WriteLine("ACTUAL RESTART PASS: " + oldVersion + " -> " + newVersion + ", old PID " + pid + ", new PID " + newPid);
                    if (newVersion >= new Version(0, 9, 44))
                    {
                        using (var http = new HttpClient(new HttpClientHandler { UseProxy = false }))
                        {
                            http.Timeout = TimeSpan.FromSeconds(15);
                            var origin = "http://127.0.0.1:" + port;
                            http.DefaultRequestHeaders.Accept.ParseAdd("application/json");
                            http.DefaultRequestHeaders.Accept.ParseAdd("text/event-stream");
                            using (var response = await http.PostAsync(origin + "/wjk", new StringContent(
                                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"protected-update-test\",\"version\":\"1\"}}}", Encoding.UTF8, "application/json")).ConfigureAwait(false))
                            {
                                response.EnsureSuccessStatusCode();
                                http.DefaultRequestHeaders.Add("Mcp-Session-Id", response.Headers.GetValues("Mcp-Session-Id").Single());
                                http.DefaultRequestHeaders.Add("Mcp-Protocol-Version", "2025-06-18");
                            }
                            try
                            {
                                using (var stream = await http.GetAsync(origin + "/wjk", HttpCompletionOption.ResponseHeadersRead).ConfigureAwait(false))
                                {
                                    stream.EnsureSuccessStatusCode();
                                    bool deferred = false;
                                    try { await controller.StopForUpdateAsync(server).ConfigureAwait(false); }
                                    catch (UpdateDeferredException) { deferred = true; }
                                    Assert(deferred, "new server controller rejects idle live session");
                                    using (var response = await http.PostAsync(origin + "/admin/shutdown?idle=1", new ByteArrayContent(new byte[0])).ConfigureAwait(false))
                                        Assert(response.StatusCode == System.Net.HttpStatusCode.Conflict, "server rejects idle shutdown under admission lock");
                                    using (var response = await http.PostAsync(origin + "/wjk", new StringContent(
                                        "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}", Encoding.UTF8, "application/json")).ConfigureAwait(false))
                                        response.EnsureSuccessStatusCode();
                                }
                                bool deferredReconnect = false;
                                try { await controller.StopForUpdateAsync(server).ConfigureAwait(false); }
                                catch (UpdateDeferredException) { deferredReconnect = true; }
                                Assert(deferredReconnect, "new controller protects detached session");
                            }
                            finally
                            {
                                using (var response = await http.DeleteAsync(origin + "/wjk").ConfigureAwait(false))
                                    response.EnsureSuccessStatusCode();
                            }
                        }
                        Console.WriteLine("ACTUAL UPDATE GUARD PASS: live and detached sessions protected; same session still responds");
                    }
                    if (newVersion >= new Version(0, 9, 46))
                    {
                        using (var http = new HttpClient(new HttpClientHandler { UseProxy = false }))
                        {
                            http.Timeout = TimeSpan.FromSeconds(15);
                            var origin = "http://127.0.0.1:" + port;
                            http.DefaultRequestHeaders.Accept.ParseAdd("application/json");
                            http.DefaultRequestHeaders.Accept.ParseAdd("text/event-stream");
                            using (var response = await http.PostAsync(origin + "/wjk", new StringContent(
                                "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"clientInfo\":{\"name\":\"confirmed-update-test\",\"version\":\"1\"}}}", Encoding.UTF8, "application/json")).ConfigureAwait(false))
                            {
                                response.EnsureSuccessStatusCode();
                                http.DefaultRequestHeaders.Add("Mcp-Session-Id", response.Headers.GetValues("Mcp-Session-Id").Single());
                                http.DefaultRequestHeaders.Add("Mcp-Protocol-Version", "2025-06-18");
                            }
                            using (var stream = await http.GetAsync(origin + "/wjk", HttpCompletionOption.ResponseHeadersRead).ConfigureAwait(false))
                            {
                                stream.EnsureSuccessStatusCode();
                                Assert(await controller.StopForUpdateAsync(server, allowIdleSessions: true).ConfigureAwait(false),
                                    "confirmed maintenance closes an actually connected idle SSE session");
                            }
                        }
                        await controller.StartForUpdateAsync(server, newVersion).ConfigureAwait(false);
                        Assert(File.ReadAllBytes(store.ConfigPath).SequenceEqual(config) && File.ReadAllText(marker) == "한글🙂",
                            "confirmed restart preserves configuration and user files");
                        Console.WriteLine("ACTUAL CONFIRMED IDLE RESTART PASS: GUI controller closes idle live session, starts same verified version");
                    }
                    if (newVersion >= new Version(0, 9, 41))
                    {
                        // Exercise the same persisted settings and graceful
                        // controller restart used by the new extension page.
                        // Only the disposable server's capability flags change.
                        var originalOwner = store.OwnerToken;
                        store.SetExtensions(new ExtensionSettings { ToolMode = "full", DesktopControl = true, BrowserControl = true, SystemControl = newVersion >= new Version(0, 9, 43) });
                        await controller.StopForUpdateAsync(server).ConfigureAwait(false);
                        await controller.StartForUpdateAsync(server, newVersion).ConfigureAwait(false);
                        var extended = await controller.GetStateAsync().ConfigureAwait(false);
                        Assert(Json.Flag(extended, "extension_settings_supported") &&
                            Json.Text(extended, "extension_settings_source") == "config" &&
                            Json.Text(extended, "tool_mode") == "full" && Json.Number(extended, "tool_count") == (newVersion >= new Version(0, 9, 43) ? 43 : 40) &&
                            Json.Flag(extended, "desktop_control_enabled") && Json.Flag(extended, "browser_control_enabled"),
                            "actual UI configuration enables full catalog and control flags after safe restart");
                        if (newVersion >= new Version(0, 9, 43))
                            Assert(Json.Flag(extended, "system_control_enabled"), "actual system opt-in enabled");
                        store.SetExtensions(new ExtensionSettings());
                        await controller.StopForUpdateAsync(server).ConfigureAwait(false);
                        await controller.StartForUpdateAsync(server, newVersion).ConfigureAwait(false);
                        var reverted = await controller.GetStateAsync().ConfigureAwait(false);
                        Assert(Json.Text(reverted, "tool_mode") == "compact" && Json.Number(reverted, "tool_count") == (newVersion >= new Version(0, 9, 43) ? 24 : 21) &&
                            !Json.Flag(reverted, "desktop_control_enabled") && !Json.Flag(reverted, "browser_control_enabled") &&
                            new JsonStore(store.DataDirectory).OwnerToken == originalOwner && File.ReadAllText(marker) == "한글🙂",
                            "actual UI configuration explicitly disables both flags and preserves data");
                        if (newVersion >= new Version(0, 9, 43))
                            Assert(!Json.Flag(reverted, "system_control_enabled"), "actual system opt-in disabled");
                        Console.WriteLine("ACTUAL EXTENSION SETTINGS PASS: persisted enable/full and disable/compact via safe controller restart");
                    }
                }
                finally { await controller.StopForUpdateAsync(server).ConfigureAwait(false); }
            }
        }

        private static void VerifyUpdater(string root)
        {
            var version = new Version(0, 9, 16);
            var assets = new[] { new {
                name = "webjku-0.9.16-windows-x64.zip",
                digest = "sha256:" + new string('a', 64),
                browser_download_url = "https://github.com/UzuCore/wjk/releases/download/v0.9.16/webjku-0.9.16-windows-x64.zip",
                size = 123
            } };
            var json = new JavaScriptSerializer().Serialize(new { draft = false, prerelease = false, tag_name = "v0.9.16", assets });
            Assert(ReleaseUpdater.ParseRelease(json, new Version(0, 9, 15)).Version == version, "update newer stable version");
            Assert(ReleaseUpdater.ParseRelease(json, version) == null, "update no downgrade or duplicate");
            ExpectUpdateFailure(() => ReleaseUpdater.ParseRelease(json.Replace("github.com", "example.invalid"), new Version(0, 9, 15)));
            ExpectUpdateFailure(() => ReleaseUpdater.ParseRelease(json.Replace("sha256:", "sha1:"), new Version(0, 9, 15)));
            var files = new System.Collections.Generic.Dictionary<string, byte[]> {
                ["webjku.exe"] = new byte[] {1, 2, 3}, ["wejksv.exe"] = new byte[] {4, 5},
                ["tools/rg.exe"] = new byte[] {6}, ["tools/safe_update.ps1"] = new byte[] {7},
                ["third_party/ripgrep/LICENSE-MIT"] = new byte[] {8}, ["third_party/ripgrep/UNLICENSE"] = new byte[] {9},
                ["README.md"] = new byte[] {10}, ["AI_INSTALL_GUIDE.md"] = new byte[] {11},
                ["VERSION.txt"] = Encoding.UTF8.GetBytes("0.9.16\n")
            };
            files["SHA256SUMS.txt"] = Encoding.UTF8.GetBytes(
                ReleaseUpdater.Hash(files["webjku.exe"]) + "  webjku.exe\n" +
                ReleaseUpdater.Hash(files["wejksv.exe"]) + "  wejksv.exe\n");
            Func<byte[]> zip = () => {
                using (var output = new MemoryStream())
                {
                    using (var archive = new System.IO.Compression.ZipArchive(output, System.IO.Compression.ZipArchiveMode.Create, true))
                        foreach (var pair in files)
                            using (var stream = archive.CreateEntry(pair.Key).Open()) stream.Write(pair.Value, 0, pair.Value.Length);
                    return output.ToArray();
                }
            };
            var bytes = zip();
            var release = new ReleaseUpdater.Release { Version = version, Size = bytes.Length, Hash = ReleaseUpdater.Hash(bytes) };
            Assert(ReleaseUpdater.VerifyPackage(bytes, release).Count == 10, "update archive and inner manifests verified");
            bytes[0] ^= 1;
            ExpectUpdateFailure(() => ReleaseUpdater.VerifyPackage(bytes, release));
            files["../escape.exe"] = new byte[] {1};
            bytes = zip(); release.Size = bytes.Length; release.Hash = ReleaseUpdater.Hash(bytes);
            ExpectUpdateFailure(() => ReleaseUpdater.VerifyPackage(bytes, release));
            files.Remove("../escape.exe");
            files["wejksv.exe"] = new byte[] {0};
            bytes = zip(); release.Size = bytes.Length; release.Hash = ReleaseUpdater.Hash(bytes);
            ExpectUpdateFailure(() => ReleaseUpdater.VerifyPackage(bytes, release));
            // Actual disk rollback: the second item conflicts after the first was installed.
            string dir = Path.Combine(root, "updater"); Directory.CreateDirectory(dir);
            var first = Path.Combine(dir, "first");
            var second = Path.Combine(dir, "second");
            var next = Path.Combine(dir, "new");
            File.WriteAllBytes(first, new byte[] {1}); File.WriteAllBytes(second, new byte[] {2}); File.WriteAllBytes(next, new byte[] {3});
            var items = new[] {
                new ReleaseUpdater.Item { Destination = first, Staged = next, Backup = Path.Combine(dir, "old"),
                    BeforeHash = ReleaseUpdater.Hash(new byte[] {1}), AfterHash = ReleaseUpdater.Hash(new byte[] {3}) },
                new ReleaseUpdater.Item { Destination = second, Staged = next, Backup = Path.Combine(dir, "old2"),
                    BeforeHash = ReleaseUpdater.Hash(new byte[] {9}), AfterHash = ReleaseUpdater.Hash(new byte[] {3}) }
            };
            ExpectUpdateFailure(() => ReleaseUpdater.Swap(items));
            Assert(File.ReadAllBytes(first).SequenceEqual(new byte[] {1}) &&
                File.ReadAllBytes(second).SequenceEqual(new byte[] {2}), "update rollback preserves both existing files");
            ReleaseUpdater.Swap(new[] { new ReleaseUpdater.Item { Destination = first, Staged = next, Backup = Path.Combine(dir, "old"),
                BeforeHash = ReleaseUpdater.Hash(new byte[] {1}), AfterHash = ReleaseUpdater.Hash(new byte[] {3}) } });
            Assert(File.ReadAllBytes(first).SequenceEqual(new byte[] {3}) &&
                File.ReadAllBytes(Path.Combine(dir, "old")).SequenceEqual(new byte[] {1}), "update verified swap and prior image retained");
            Console.WriteLine("Release updater tests passed");
        }

        private static void ExpectUpdateFailure(Action action)
        {
            bool rejected = false;
            try { action(); }
            catch (IOException) { rejected = true; }
            catch (InvalidDataException) { rejected = true; }
            Assert(rejected, "invalid update rejected");
        }

        private static void Assert(bool condition, string name)
        {
            if (!condition) throw new InvalidOperationException("Failed: " + name);
        }
    }
}
