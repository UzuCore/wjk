using System;
using System.Collections.Generic;
using System.Drawing;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace WebJku
{
    internal sealed partial class MainForm
    {
        private readonly ComboBox _extensionToolMode = new FluentComboBox();
        private readonly CheckBox _extensionDesktop = new FluentCheckBox();
        private readonly CheckBox _extensionBrowser = new FluentCheckBox();
        private readonly CheckBox _extensionSystem = new FluentCheckBox();
        private readonly Label _extensionServer = new Label();
        private readonly Label _extensionNotice = new Label();
        private readonly Label _extensionModeStatus = new Label();
        private readonly Dictionary<string, Label> _extensionStatuses = new Dictionary<string, Label>();
        private Button _extensionSave;
        private Button _extensionApply;
        private bool _extensionLoading;

        private static Label ExtensionLabel(string text, bool muted = false)
        {
            return new Label
            {
                Text = text, Dock = DockStyle.Fill, Margin = new Padding(2, 0, 6, 0),
                ForeColor = muted ? DashboardTheme.Muted : TextColor,
                BackColor = DashboardTheme.Surface, TextAlign = ContentAlignment.MiddleLeft,
                AutoEllipsis = true
            };
        }

        private static void ExtensionRow(TableLayoutPanel table, int height, Control left, Control right = null)
        {
            int row = table.RowCount++;
            table.RowStyles.Add(new RowStyle(SizeType.Absolute, height));
            table.Controls.Add(left, 0, row);
            if (right == null) table.SetColumnSpan(left, 2);
            else table.Controls.Add(right, 1, row);
        }

        private static Control ExtensionDescription(string title, string description, Control setting = null)
        {
            var row = new TableLayoutPanel
            {
                Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 2,
                Margin = new Padding(0, 3, 8, 3), BackColor = DashboardTheme.Surface
            };
            row.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            row.RowStyles.Add(new RowStyle(SizeType.Absolute, 25));
            row.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            row.Controls.Add(setting ?? ExtensionLabel(title), 0, 0);
            row.Controls.Add(ExtensionLabel(description, true), 0, 1);
            return row;
        }

        private void BuildExtensionsTab(Control tab)
        {
            var layout = PageLayout(3);
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 42));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
            var scroll = new Panel { Dock = DockStyle.Fill, AutoScroll = true, Margin = new Padding(0),
                BackColor = DashboardTheme.Surface };
            scroll.HandleCreated += (sender, args) => NativeMethods.ApplyDarkControlTheme(scroll.Handle);
            var table = new TableLayoutPanel
            {
                Dock = DockStyle.Top, AutoSize = true, AutoSizeMode = AutoSizeMode.GrowAndShrink,
                ColumnCount = 2, RowCount = 0, Margin = new Padding(0), Padding = new Padding(0, 0, 4, 0),
                BackColor = DashboardTheme.Surface
            };
            table.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            table.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 130));
            ExtensionRow(table, 29, CardTitle("도구 및 제어 설정"));
            _extensionServer.Name = "extensionServerStatus";
            _extensionServer.Dock = DockStyle.Fill;
            _extensionServer.ForeColor = DashboardTheme.Muted;
            _extensionServer.TextAlign = ContentAlignment.MiddleLeft;
            _extensionServer.AutoEllipsis = true;
            ExtensionRow(table, 28, _extensionServer);

            _extensionToolMode.Name = "extensionToolMode";
            _extensionToolMode.AccessibleName = "MCP 도구 모드";
            _extensionToolMode.DropDownStyle = ComboBoxStyle.DropDownList;
            _extensionToolMode.DrawMode = DrawMode.OwnerDrawFixed;
            _extensionToolMode.DrawItem += DrawWorkProfileItem;
            _extensionToolMode.ItemHeight = 24;
            _extensionToolMode.FlatStyle = FlatStyle.Flat;
            _extensionToolMode.BackColor = DashboardTheme.Field;
            _extensionToolMode.ForeColor = TextColor;
            _extensionToolMode.Items.AddRange(new object[] { "Compact · 24개", "Full · 43개" });
            _extensionToolMode.Dock = DockStyle.Fill;
            _extensionToolMode.Margin = new Padding(0);
            var modeRow = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, RowCount = 1,
                Margin = new Padding(0, 4, 8, 4), BackColor = DashboardTheme.Surface };
            modeRow.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 112));
            modeRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            modeRow.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            modeRow.Controls.Add(ExtensionLabel("MCP 도구 모드"), 0, 0);
            var frame = new FlatInputPanel(BorderColor, new Padding(4, 2, 4, 2))
            { Dock = DockStyle.Fill, Margin = new Padding(0), BackColor = DashboardTheme.Field };
            frame.Controls.Add(_extensionToolMode);
            modeRow.Controls.Add(frame, 1, 0);
            StyleExtensionStatus(_extensionModeStatus, "extensionModeStatus");
            ExtensionRow(table, 42, modeRow, _extensionModeStatus);

            ConfigureExtensionCheckBox(_extensionDesktop, "extensionDesktop", "Windows GUI 제어 사용");
            ConfigureExtensionCheckBox(_extensionBrowser, "extensionBrowser", "브라우저 제어 사용");
            ConfigureExtensionCheckBox(_extensionSystem, "extensionSystem", "Windows 시스템 도구 사용");
            ExtensionRow(table, 50, ExtensionDescription("", "창·모니터·접근성 트리·창 캡처·전경 입력", _extensionDesktop),
                NewExtensionStatus("desktop_control"));
            ExtensionRow(table, 50, ExtensionDescription("", "격리 Chrome / Edge · 접근성 트리·대기·다중 입력·캡처", _extensionBrowser),
                NewExtensionStatus("browser_control"));
            ExtensionRow(table, 50, ExtensionDescription("", "클립보드·제한된 레지스트리·프로세스 조회·로컬 알림", _extensionSystem),
                NewExtensionStatus("system_control"));
            ExtensionRow(table, 32, ExtensionLabel("제어 기능은 기본적으로 꺼져 있습니다. 신뢰하는 MCP 클라이언트에서만 사용하세요. 기존 로그인 프로필에는 연결하지 않습니다.", true));

            ExtensionRow(table, 32, CardTitle("기타 부가 기능 · 실행 상태"));
            foreach (var item in new[]
            {
                new[] { "task_plan", "작업 계획 및 체크포인트", "단계 기록·저장·재시작 후 조회 (자동 실행 없음)" },
                new[] { "syntax_cache", "구문 분석 및 캐시", "5개 언어 구문 분석·반복 검색 캐시" },
                new[] { "inspect_document", "문서 읽기", "Word · Excel · PowerPoint · PDF · 이미지 정보" },
                new[] { "document_operations", "문서 편집 및 미리보기", "원본 보존 Office 편집·PDF 페이지 처리·PNG 미리보기" },
                new[] { "project_review", "프로젝트 검토 및 진단", "코드 점검·스킬 목록·민감정보 제외 진단 보고서" },
                new[] { "resumable_copy", "파일 복사 재개", "일반 파일·SHA-256 검증·중단 복구 (덮어쓰기 없음)" },
                new[] { "conpty", "대화형 터미널", "ConPTY 기반 터미널 입력·출력·크기 조절" }
            })
                ExtensionRow(table, 44, ExtensionDescription(item[1], item[2]), NewExtensionStatus(item[0]));
            scroll.Controls.Add(table);
            layout.Controls.Add(scroll, 0, 0);
            _extensionNotice.Name = "extensionNotice";
            _extensionNotice.Dock = DockStyle.Fill;
            _extensionNotice.ForeColor = DashboardTheme.Muted;
            _extensionNotice.TextAlign = ContentAlignment.MiddleLeft;
            _extensionNotice.AutoEllipsis = true;
            layout.Controls.Add(_extensionNotice, 0, 1);
            var actions = PageActions();
            _extensionSave = ButtonFor("설정 저장", async (sender, args) => await SaveExtensionSettingsAsync(false));
            _extensionApply = ButtonFor("저장 및 안전 재시작", async (sender, args) => await SaveExtensionSettingsAsync(true), true);
            _extensionSave.Name = "extensionSave";
            _extensionApply.Name = "extensionApply";
            actions.Controls.Add(_extensionSave);
            actions.Controls.Add(_extensionApply);
            layout.Controls.Add(actions, 0, 2);
            tab.Controls.Add(layout);
            _extensionToolMode.SelectedIndexChanged += (sender, args) => ExtensionSelectionChanged();
            _extensionDesktop.CheckedChanged += (sender, args) => ExtensionSelectionChanged();
            _extensionBrowser.CheckedChanged += (sender, args) => ExtensionSelectionChanged();
            _extensionSystem.CheckedChanged += (sender, args) => ExtensionSelectionChanged();
        }

        private void ConfigureExtensionCheckBox(CheckBox box, string name, string text)
        {
            box.Name = name;
            box.AccessibleName = text;
            box.Text = text;
            box.Dock = DockStyle.Fill;
            box.Margin = new Padding(2, 0, 0, 0);
            box.BackColor = DashboardTheme.Surface;
            box.ForeColor = TextColor;
        }

        private static void StyleExtensionStatus(Label label, string name)
        {
            label.Name = name;
            label.Dock = DockStyle.Fill;
            label.Margin = new Padding(0, 0, 2, 0);
            label.TextAlign = ContentAlignment.MiddleRight;
            label.AutoEllipsis = true;
            label.ForeColor = DashboardTheme.Muted;
        }

        private Label NewExtensionStatus(string key)
        {
            var label = new Label();
            StyleExtensionStatus(label, "extensionStatus_" + key);
            _extensionStatuses.Add(key, label);
            return label;
        }

        private ExtensionSettings SelectedExtensions()
        {
            return new ExtensionSettings
            {
                ToolMode = _extensionToolMode.SelectedIndex == 1 ? "full" : "compact",
                DesktopControl = _extensionDesktop.Checked,
                BrowserControl = _extensionBrowser.Checked,
                SystemControl = _extensionSystem.Checked
            };
        }

        private void LoadExtensionControls()
        {
            _extensionLoading = true;
            try
            {
                var settings = _config.Extensions;
                _extensionToolMode.SelectedIndex = settings.ToolMode == "full" ? 1 : 0;
                _extensionDesktop.Checked = settings.DesktopControl;
                _extensionBrowser.Checked = settings.BrowserControl;
                _extensionSystem.Checked = settings.SystemControl;
            }
            finally { _extensionLoading = false; }
            UpdateExtensionStatus(_state);
        }

        private void ExtensionSelectionChanged()
        {
            if (!_loading && !_extensionLoading) UpdateExtensionStatus(_state);
        }

        private static void SetExtensionStatus(Label label, string value, Color color)
        {
            if (label.Text != value) label.Text = value;
            if (label.ForeColor != color) label.ForeColor = color;
        }

        private void UpdateExtensionStatus(Dictionary<string, object> state)
        {
            if (_extensionSave == null) return;
            var saved = _config.Extensions;
            bool dirty = !SelectedExtensions().Matches(saved);
            _extensionSave.Enabled = (dirty || !_config.HasExtensionSettings) && !_serverControlBusy && !_updateApplying;
            _extensionApply.Enabled = !_serverControlBusy && !_updateApplying;
            if (state == null)
            {
                _extensionServer.Text = "서버 연결 없음 · 저장된 설정을 표시하고 있습니다.";
                SetExtensionStatus(_extensionModeStatus, "확인 불가", DashboardTheme.Muted);
                foreach (var label in _extensionStatuses.Values)
                    SetExtensionStatus(label, "확인 불가", DashboardTheme.Muted);
                _extensionNotice.ForeColor = dirty ? DashboardTheme.Amber : DashboardTheme.Muted;
                _extensionNotice.Text = dirty ? "저장되지 않은 변경 사항이 있습니다." : "서버 시작 시 저장된 설정이 적용됩니다.";
                return;
            }
            var supported = Json.Flag(state, "extension_settings_supported");
            var capabilities = state.ContainsKey("extension_capabilities") ? Json.Map(state["extension_capabilities"]) : new Dictionary<string, object>();
            var runtime = new ExtensionSettings
            {
                ToolMode = Json.Text(state, "tool_mode", "compact"),
                DesktopControl = Json.Flag(state, "desktop_control_enabled"),
                BrowserControl = Json.Flag(state, "browser_control_enabled"),
                SystemControl = Json.Flag(state, "system_control_enabled")
            };
            _extensionServer.Text = "실행 서버 v" + Json.Text(state, "version", "?") + " · " +
                (supported ? "설정 연동 지원" : "설정 연동은 v0.9.41부터 지원");
            SetExtensionStatus(_extensionModeStatus, (runtime.ToolMode == "full" ? "Full" : "Compact") +
                " · " + Json.Number(state, "tool_count") + "개", DashboardTheme.Accent);
            SetExtensionStatus(_extensionStatuses["desktop_control"], runtime.DesktopControl ? "켜짐" : "꺼짐",
                runtime.DesktopControl ? DashboardTheme.Green : DashboardTheme.Muted);
            SetExtensionStatus(_extensionStatuses["browser_control"], runtime.BrowserControl ? "켜짐" : "꺼짐",
                runtime.BrowserControl ? DashboardTheme.Green : DashboardTheme.Muted);
            SetExtensionStatus(_extensionStatuses["system_control"], !state.ContainsKey("system_control_enabled") ? "업데이트 필요" : runtime.SystemControl ? "켜짐" : "꺼짐",
                runtime.SystemControl ? DashboardTheme.Green : DashboardTheme.Muted);
            foreach (var key in new[] { "task_plan", "syntax_cache", "inspect_document", "document_operations", "project_review", "resumable_copy", "conpty" })
            {
                bool known = key == "conpty" ? state.ContainsKey("conpty_available") : capabilities.ContainsKey(key);
                bool available = key == "conpty" ? Json.Flag(state, "conpty_available") : Json.Flag(capabilities, key);
                string text = !known ? "확인 불가" : available ? "사용 가능" : "사용 불가";
                var color = !known ? DashboardTheme.Muted : available ? DashboardTheme.Green : DashboardTheme.Amber;
                if (key == "resumable_copy" && available && state.ContainsKey("interrupted_transfer"))
                {
                    var transfer = Json.Map(state["interrupted_transfer"]);
                    if (Json.Flag(transfer, "pending"))
                    {
                        text = Json.Flag(transfer, "active") ? "복사 진행 중" : "복구 대기";
                        color = DashboardTheme.Amber;
                    }
                }
                SetExtensionStatus(_extensionStatuses[key], text, color);
            }
            _extensionNotice.ForeColor = dirty || !supported || !runtime.Matches(saved) ? DashboardTheme.Amber : DashboardTheme.Muted;
            _extensionNotice.Text = !supported ? "먼저 서버를 v0.9.41 이상으로 업데이트하세요." :
                dirty ? "저장되지 않은 변경 사항이 있습니다. 저장 후 서버를 재시작하면 적용됩니다." :
                !_config.HasExtensionSettings ? "기존 환경 변수 모드입니다. 설정을 저장하면 저장값이 우선 적용됩니다." :
                !runtime.Matches(saved) ? "저장 설정과 실행 상태가 다릅니다. 서버 재시작 후 적용됩니다." :
                "저장 설정이 실행 서버에 적용되어 있습니다. 도구 모드 변경 후 MCP 연결을 새로 고치세요.";
        }

        private async Task SaveExtensionSettingsAsync(bool restart)
        {
            if (_serverControlBusy || _updateApplying) return;
            var previous = _config.Extensions;
            var selected = SelectedExtensions();
            if ((!previous.DesktopControl && selected.DesktopControl) || (!previous.BrowserControl && selected.BrowserControl) || (!previous.SystemControl && selected.SystemControl))
            {
                if (MessageBox.Show(this,
                    "제어 기능을 켜면 신뢰하는 MCP 클라이언트가 Windows 창, 별도 브라우저 또는 허용된 시스템 도구를 사용할 수 있습니다. 시스템 도구의 클립보드 및 레지스트리 작업은 명시적인 요청과 확인이 필요합니다.\n\n설정을 저장하시겠습니까?",
                    "부가 기능 활성화", MessageBoxButtons.YesNo, MessageBoxIcon.Warning) != DialogResult.Yes)
                    return;
            }
            _serverControlBusy = true;
            UpdateExtensionStatus(_state);
            try
            {
                var serverPath = _server.FindServerExecutable();
                var version = ReleaseUpdater.DiskVersion(serverPath);
                if (version < new Version(0, 9, 41))
                    throw new InvalidOperationException("부가 기능 설정을 지원하는 서버 v0.9.41 이상이 필요합니다.");
                if (selected.SystemControl && version < new Version(0, 9, 43))
                    throw new InvalidOperationException("시스템 도구를 지원하는 서버 v0.9.43 이상이 필요합니다.");
                if (!selected.Matches(previous) || !_config.HasExtensionSettings) _config.SetExtensions(selected);
                if (_state == null) SetAuthority(selected.ToolMode);
                if (!restart)
                {
                    SetMessage("부가 기능 설정을 저장했습니다 · 다음 서버 재시작부터 적용됩니다");
                    return;
                }
                SetMessage("서버 작업이 없는지 확인하고 안전하게 재시작합니다");
                await _server.StopForUpdateAsync(serverPath);
                await _server.StartForUpdateAsync(serverPath, version);
                await RefreshStateAsync(true);
                SetMessage("서버 재시작 완료 · MCP 클라이언트 연결을 새로 고치세요");
            }
            catch (UpdateDeferredException error) { SetMessage("설정 저장 완료 · 재시작 보류 · " + error.Message); }
            catch (Exception error) { ShowControlError("부가 기능 설정 적용 실패", error); }
            finally
            {
                _serverControlBusy = false;
                UpdateExtensionStatus(_state);
            }
        }
    }
}
