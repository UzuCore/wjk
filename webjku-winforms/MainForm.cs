using System;
using System.Collections.Generic;
using System.Drawing;
using System.Globalization;
using System.Linq;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace WebJku
{
    internal sealed partial class MainForm : Form
    {
        private readonly JsonStore _config;
        private readonly ServerController _server;
        private readonly Timer _timer;
        private readonly NotifyIcon _trayIcon;
        private readonly Label _statusDot = new Label();
        private readonly Label _statusText = new Label();
        private readonly TextBox _endpoint = new TextBox();
        private readonly TextBox _ownerToken = new TextBox();
        private readonly CheckBox _autostart = new FluentCheckBox();
        private readonly ComboBox _workProfile = new FluentComboBox();
        private readonly ToolTip _workProfileToolTip = new ToolTip();
        private readonly ToolTip _oauthRefreshToolTip = new ToolTip();
        private readonly Label _summary = new Label();
        private readonly Label _message = new Label();
        private readonly Label _pageTitle = new Label();
        private readonly Panel _pageHost = new Panel();
        private readonly Panel[] _pages = new Panel[AuthorityPageIndex + 1];
        private readonly List<Button> _navigationButtons = new List<Button>();
        private readonly DataGridView _sessions;
        private readonly DataGridView _connections;
        private readonly DataGridView _diagnostics;
        private readonly DataGridView _pathRules;
        private readonly RichTextBox _authority = new RichTextBox();
        private TableLayoutPanel _rootLayout;
        private Control _endpointRow;
        private Control _oauthPanel;
        private Control _serverControls;
        private Dictionary<string, object> _state;
        private object[] _renderedDiagnostics;
        private bool _refreshBusy;
        private bool _refreshPending;
        private bool _loading = true;
        private bool _ownerVisible;
        private bool _exitRequested;
        private bool _updateBusy;
        private bool _updateApplying;
        private Button _updateButton;
        private bool _serverControlBusy;
        internal bool RelaunchAfterUpdate { get; private set; }
        private int _selectedPageIndex;
        private string _lastError = "";

        private static readonly Color SidebarColor = DashboardTheme.Sidebar;
        private static readonly Color SidebarSelectedColor = DashboardTheme.Accent;
        private static readonly Color WorkAreaColor = DashboardTheme.Canvas;
        private static readonly Color BorderColor = DashboardTheme.Border;
        private static readonly Color HeaderColor = DashboardTheme.GridHeader;
        private static readonly Color TextColor = DashboardTheme.Ink;
        private readonly Label _pageDescription = new Label();
        private readonly Label[] _metricValues = { new Label(), new Label(), new Label() };
        private Control _serverCard;
        private Control _metricStrip;

        private const int SessionPageIndex = 0;
        private const int ConnectionPageIndex = 1;
        private const int DiagnosticPageIndex = 2;
        private const int PathPolicyPageIndex = 3;
        private const int ExtensionsPageIndex = 4;
        private const int AuthorityPageIndex = 5;
        internal const int DefaultWindowHeight = 800;
        internal const int MinimumWindowHeight = 800;
        internal const bool NewAccessRuleAllowsRead = true;
        internal const bool NewAccessRuleAllowsWrite = true;

        internal static string[] MainTabTitles()
        {
            return new[] { "채팅 세션", "접속 기록", "오류 진단", "접근 제한", "부가 기능", "권위 문서" };
        }

        internal static bool PageShowsServerMenu(int pageIndex)
        {
            return pageIndex >= SessionPageIndex && pageIndex < ExtensionsPageIndex;
        }

        internal static string SessionDisplayName(Dictionary<string, object> row)
        {
            var browserTitle = Json.Text(row, "browser_title");
            return string.IsNullOrWhiteSpace(browserTitle)
                ? Json.Text(row, "label", "채팅")
                : browserTitle;
        }

        internal static string StateSummary(Dictionary<string, object> state)
        {
            return string.Format(CultureInfo.InvariantCulture,
                "채팅 {0} · 오류 {1} · 경고 {2} · {3}",
                Json.Number(state, "active_chat_sessions"),
                Json.Number(state, "diagnostic_errors"), Json.Number(state, "diagnostic_warnings"),
                WorkProfileLabel(Json.Text(state, "work_profile", "balanced")));
        }

        public MainForm() : this(true) { }

        internal MainForm(bool initializeRuntime)
        {
            var dataDirectory = Environment.GetEnvironmentVariable("WEBJK_DATA_DIR");
            if (string.IsNullOrWhiteSpace(dataDirectory))
                dataDirectory = System.IO.Path.Combine(
                    Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "webjk");
            dataDirectory = System.IO.Path.GetFullPath(dataDirectory);
            _config = new JsonStore(dataDirectory);
            _server = new ServerController(_config);
            _sessions = CreateGrid(
                new[] { "이름", "상태", "세션 ID", "사용자", "최초 활동", "최근 활동", "호출 수", "최근 도구", "최근 반환", "환경" },
                new[] { 90, 75, 125, 105, 145, 145, 78, 150, 155, 240 });
            _connections = CreateGrid(
                new[] { "IP", "활성", "최초 접속", "최근 접속", "요청 수", "클라이언트" },
                new[] { 110, 55, 145, 145, 70, 300 });
            _diagnostics = CreateGrid(
                new[] { "시각", "수준", "출처", "작업", "내용" },
                new[] { 145, 65, 100, 150, 430 });
            _pathRules = CreatePathRuleGrid();

            Text = RunningVersionTitle();
            ClientSize = new Size(1120, DefaultWindowHeight);
            MinimumSize = new Size(900, MinimumWindowHeight);
            StartPosition = FormStartPosition.CenterScreen;
            FormBorderStyle = FormBorderStyle.None;
            Font = new Font("Segoe UI", 9F, FontStyle.Regular, GraphicsUnit.Point);
            BackColor = WorkAreaColor;
            ForeColor = TextColor;
            try { Icon = Icon.ExtractAssociatedIcon(typeof(MainForm).Assembly.Location); } catch { }

            BuildLayout();
            LoadSettings();

            _trayIcon = CreateTrayIcon(initializeRuntime);

            _timer = new Timer { Interval = 5000 };
            _timer.Tick += async (sender, args) => await RefreshStateAsync();
            if (initializeRuntime)
            {
                _timer.Start();
                Shown += async (sender, args) =>
                {
                    UpdateWindowShape();
                    await RefreshStateAsync(true);
                    await CheckForUpdateAsync(false);
                };
            }
            FormClosing += HandleFormClosing;
            Resize += (sender, args) =>
            {
                UpdateWindowShape();
            };
            FormClosed += (sender, args) =>
            {
                _timer.Stop();
                _trayIcon.Visible = false;
                _trayIcon.ContextMenuStrip.Dispose();
                _trayIcon.Dispose();
                _workProfileToolTip.Dispose();
                _oauthRefreshToolTip.Dispose();
                _server.Dispose();
            };
            _loading = false;
        }

        private NotifyIcon CreateTrayIcon(bool visible)
        {
            var menu = new ContextMenuStrip();
            var open = new ToolStripMenuItem("웹쫀쿠 열기") { Font = new Font(Font, FontStyle.Bold) };
            open.Click += (sender, args) => RestoreFromTray();
            var exit = new ToolStripMenuItem("UI 종료");
            exit.Click += (sender, args) => ExitFromTray();
            var update = new ToolStripMenuItem("업데이트 확인");
            update.Click += async (sender, args) => await CheckForUpdateAsync(true);
            menu.Items.Add(open);
            menu.Items.Add(update);
            menu.Items.Add(new ToolStripSeparator());
            menu.Items.Add(exit);

            var tray = new NotifyIcon
            {
                Icon = Icon ?? SystemIcons.Application,
                Text = RunningVersionTitle(),
                ContextMenuStrip = menu,
                Visible = visible
            };
            tray.DoubleClick += (sender, args) => RestoreFromTray();
            return tray;
        }

        private void HandleFormClosing(object sender, FormClosingEventArgs args)
        {
            if (_updateApplying && args.CloseReason == CloseReason.UserClosing)
            {
                args.Cancel = true;
                return;
            }
            if (!TrayWindowPolicy.ShouldHide(args.CloseReason, _exitRequested)) return;
            args.Cancel = true;
            HideToTray();
        }

        private void HideToTray()
        {
            ShowInTaskbar = false;
            Hide();
            SetMessage("UI는 작업표시줄 알림 영역에서 계속 실행 중입니다");
        }

        private void RestoreFromTray()
        {
            if (IsDisposed) return;
            ShowInTaskbar = true;
            Show();
            if (WindowState == FormWindowState.Minimized) WindowState = FormWindowState.Normal;
            Activate();
        }

        private void ExitFromTray()
        {
            if (_updateApplying) { SetMessage("업데이트 파일 갱신 중에는 UI를 종료할 수 없습니다."); return; }
            _exitRequested = true;
            _trayIcon.Visible = false;
            Close();
        }

        private async Task CheckForUpdateAsync(bool manual)
        {
            if (_updateBusy || IsDisposed || Disposing) return;
            _updateBusy = true;
            _updateButton.Enabled = false;
            bool activationAttempted = false;
            try
            {
                if (manual) SetMessage("업데이트를 확인하는 중입니다.");
                using (var updater = new ReleaseUpdater())
                {
                    var current = await Task.Run(() => ReleaseUpdater.DiskVersion(Application.ExecutablePath));
                    var release = await updater.CheckAsync(current);
                    if (IsDisposed || Disposing) return;
                    if (release == null)
                    {
                        if (ReleaseUpdater.NeedsRestart(current, typeof(MainForm).Assembly.GetName().Version,
                            _state == null ? "" : Json.Text(_state, "version")))
                            SetMessage("최신 파일이 설치되어 있습니다 · UI 또는 서버 재시작이 필요합니다.");
                        else if (manual) SetMessage("최신 버전입니다.");
                        return;
                    }
                    var confirm = MessageBox.Show(this,
                        "웹쫀쿠 " + release.Version.ToString(3) + " 업데이트가 있습니다.\n" +
                        "GitHub 공식 릴리스의 SHA-256을 확인한 뒤 실행 파일을 갱신합니다.\n" +
                        "서명되지 않은 배포본일 수 있습니다.\n" +
                        "실행 중인 호출 또는 작업이 있으면 설치를 보류합니다.\n" +
                        "대기 중인 MCP 연결은 종료되며 업데이트 후 다시 연결해야 할 수 있습니다.\n" +
                        "모든 AI 작업을 마친 상태에서만 승인해 주세요. 설치하시겠습니까?",
                        "웹쫀쿠 업데이트", MessageBoxButtons.YesNo, MessageBoxIcon.Information);
                    if (confirm != DialogResult.Yes)
                    {
                        if (manual) SetMessage("업데이트를 취소했습니다.");
                        return;
                    }
                    SetMessage("업데이트를 다운로드하고 검증하는 중입니다.");
                    var files = await updater.DownloadAsync(release);
                    if (IsDisposed || Disposing) return;
                    var ui = Application.ExecutablePath;
                    var server = _server.FindServerExecutable();
                    if (_serverControlBusy) throw new InvalidOperationException("서버 제어 작업이 진행 중입니다. 완료 후 다시 시도하세요.");
                    activationAttempted = true;
                    _updateApplying = true;
                    _timer.Stop();
                    _serverControls.Enabled = false;
                    _oauthPanel.Enabled = false;
                    _pageHost.Enabled = false;
                    try
                    {
                        SetMessage("서버 작업을 확인하고 업데이트를 적용하는 중입니다.");
                        await ReleaseUpdater.ActivateAndRestartAsync(
                            () => _server.StopForUpdateAsync(server, allowIdleSessions: true),
                            () => Task.Run(() => ReleaseUpdater.InstallForRestart(ui, server, release, files)),
                            expected => _server.StartForUpdateAsync(server, expected),
                            () => _server.ConfirmStoppedAsync(server),
                            ReleaseUpdater.DiskVersion(server));
                        RelaunchAfterUpdate = true;
                    }
                    finally
                    {
                        _updateApplying = false;
                        _serverControls.Enabled = true;
                        _oauthPanel.Enabled = true;
                        _pageHost.Enabled = true;
                    }
                    if (!IsDisposed && !Disposing)
                    {
                        SetMessage("업데이트 완료 · UI를 다시 시작합니다.");
                        ExitFromTray();
                    }
                }
            }
            catch (Exception error)
            {
                if (error is UpdateDeferredException)
                {
                    if (!IsDisposed && !Disposing) SetMessage("업데이트 보류 · " + error.Message);
                }
                else if ((manual || activationAttempted) && !IsDisposed && !Disposing) ShowControlError("업데이트 실패", error);
                else if (!IsDisposed && !Disposing) SetMessage("업데이트 확인 실패: 트레이 메뉴에서 다시 확인할 수 있습니다.");
            }
            finally
            {
                _updateBusy = false;
                if (!IsDisposed && !Disposing)
                {
                    _updateButton.Enabled = true;
                    if (!RelaunchAfterUpdate) _timer.Start();
                }
            }
        }

        private void LoadSettings()
        {
            _ownerToken.Text = _config.OwnerToken;
            _workProfile.SelectedIndex = WorkProfileIndex(_config.WorkProfile);
            try { _autostart.Checked = _server.IsAutostartEnabled(); }
            catch { _autostart.Checked = _config.Autostart; }
            UpdateEndpointPreview();
            SetAuthority(_config.Extensions.ToolMode);
            LoadPathRules();
            LoadExtensionControls();
        }

        private async Task RefreshStateAsync(bool force = false)
        {
            if (IsDisposed || Disposing || _updateApplying) return;
            if (_refreshBusy) { _refreshPending |= force; return; }
            _refreshBusy = true;
            try
            {
                do
                {
                _refreshPending = false;
                Dictionary<string, object> state = null;
                try { state = await _server.GetStateAsync(); }
                catch { }
                if (IsDisposed || Disposing || _updateApplying) return;
                _state = state;
                UpdateExtensionStatus(state);
                if (state == null)
                {
                    SetStatus(string.IsNullOrEmpty(_lastError) ? "stopped" : "error");
                    UpdateDashboard(null);
                }
                else
                {
                    _lastError = "";
                    SetStatus("running");
                    UpdateDashboard(state);
                    ShowUserNotices(state);
                    SetAuthority(Json.Text(state, "tool_mode", "compact"));
                }
                RenderSelectedTab();
                } while (_refreshPending && !IsDisposed && !Disposing);
            }
            finally { _refreshBusy = false; }
        }

        private void RenderSelectedTab()
        {
            if (_state == null)
            {
                _renderedDiagnostics = null;
                ReplaceStableRows(_sessions, Enumerable.Empty<KeyValuePair<string, object[]>>());
                ReplaceStableRows(_connections, Enumerable.Empty<KeyValuePair<string, object[]>>());
                ReplaceStableRows(_diagnostics, Enumerable.Empty<KeyValuePair<string, object[]>>());
                return;
            }
            if (_selectedPageIndex == SessionPageIndex)
                RenderSessions(Json.Array(_state, "chat_sessions"));
            else if (_selectedPageIndex == ConnectionPageIndex)
                RenderConnections(Json.Array(_state, "connections"));
            else if (_selectedPageIndex == DiagnosticPageIndex)
            {
                var rows = Json.Array(_state, "diagnostic_events");
                if (!ReferenceEquals(rows, _renderedDiagnostics))
                {
                    RenderDiagnostics(rows);
                    _renderedDiagnostics = rows;
                }
            }
        }

        private long _lastUserNoticeId = -1;
        private object[] _lastNoticeRows;
        private string _lastNoticeEpoch;
        private void ShowUserNotices(Dictionary<string, object> state)
        {
            // Ignore history at first attachment and after server restart.
            // One newest recent notice per UI poll; no external delivery.
            string revision = Json.Text(state, "diagnostic_revision");
            int separator = revision.LastIndexOf('-');
            string epoch = separator > 0 ? revision.Substring(0, separator) : revision;
            if (!String.Equals(epoch, _lastNoticeEpoch, StringComparison.Ordinal))
            {
                _lastNoticeEpoch = epoch;
                _lastUserNoticeId = -1;
                _lastNoticeRows = null;
            }
            var rows = Json.Array(state, "diagnostic_events");
            if (ReferenceEquals(rows, _lastNoticeRows)) return;
            _lastNoticeRows = rows;
            var recent = rows.Select(Json.Map)
                .Where(row => Json.Text(row, "source") == "user_notice")
                .FirstOrDefault();
            long id = recent == null ? 0 : Json.Number(recent, "event_id");
            if (_lastUserNoticeId >= 0 && id > _lastUserNoticeId && recent != null &&
                UnixNow() - Json.Number(recent, "timestamp") <= 30)
            {
                var title = Json.Text(recent, "operation", "웹쫀쿠 알림");
                var message = Json.Text(recent, "message");
                SetMessage(title + " · " + message);
                if (_trayIcon.Visible) _trayIcon.ShowBalloonTip(5000, title, message, ToolTipIcon.Info);
            }
            _lastUserNoticeId = Math.Max(_lastUserNoticeId, id);
        }

        private void RenderSessions(object[] rows)
        {
            var cutoff = UnixNow() - 90;
            var rendered = rows.Select(item =>
            {
                var row = Json.Map(item);
                var session = Json.Text(row, "session_id");
                var subject = Json.Text(row, "subject");
                var last = Json.Number(row, "last_seen");
                var inFlight = Json.Number(row, "in_flight");
                var status = inFlight > 0 ? "작업 중" : (last >= cutoff ? "최근 활동" : "대기");
                var result = Json.Text(row, "last_status") == "error" ? "오류" : "성공";
                result += " · " + Json.Number(row, "last_result_chars").ToString("N0") + "자";
                if (Json.Flag(row, "last_truncated")) result += " · 분할";
                var duration = Json.Number(row, "last_duration_ms");
                if (duration > 0) result += " · " + duration.ToString("N0") + "ms";
                return new KeyValuePair<string, object[]>(session, new object[]
                {
                    SessionDisplayName(row), status, Tail(session, 12), Tail(subject, 10),
                    FormatTime(Json.Number(row, "first_seen")), FormatTime(last), Json.Number(row, "tool_calls"),
                    Json.Text(row, "last_tool"), result, Json.Text(row, "user_agent")
                });
            });
            ReplaceStableRows(_sessions, rendered);
        }

        private void RenderConnections(object[] rows)
        {
            var cutoff = UnixNow() - 90;
            var rendered = rows.Select(item =>
            {
                var row = Json.Map(item);
                var last = Json.Number(row, "last_seen");
                return new KeyValuePair<string, object[]>(Json.Text(row, "ip") + "\0" + Json.Text(row, "user_agent"), new object[]
                {
                    Json.Text(row, "ip", "-"), last >= cutoff ? "예" : "아니오",
                    FormatTime(Json.Number(row, "first_seen")), FormatTime(last),
                    Json.Number(row, "requests"), Json.Text(row, "user_agent")
                });
            });
            ReplaceStableRows(_connections, rendered);
        }

        private void RenderDiagnostics(object[] rows)
        {
            var levels = new Dictionary<string, string> { ["error"] = "오류", ["warning"] = "경고", ["info"] = "정보" };
            var rendered = rows.Select(item =>
            {
                var row = Json.Map(item);
                var level = Json.Text(row, "level", "-");
                if (levels.ContainsKey(level)) level = levels[level];
                return new KeyValuePair<string, object[]>(Json.Number(row, "event_id").ToString(System.Globalization.CultureInfo.InvariantCulture), new object[]
                {
                    FormatTime(Json.Number(row, "timestamp")), level, Json.Text(row, "source"),
                    Json.Text(row, "operation"), Json.Text(row, "message")
                });
            });
            ReplaceStableRows(_diagnostics, rendered);
        }

        private async Task StartServerAsync()
        {
            if (_updateApplying || _serverControlBusy) return;
            _serverControlBusy = true;
            try
            {
                var existing = await TryGetStateAsync();
                if (existing != null)
                {
                    SetMessage("서버가 이미 실행 중입니다");
                    return;
                }
                SetStatus("starting");
                SetMessage("서버를 시작하는 중입니다");
                await Task.Run(() => _server.Start());
                await WaitForServerAsync();
            }
            catch (Exception exc) { ShowControlError("시작 실패", exc); }
            finally { _serverControlBusy = false; }
        }

        private async Task StopServerAsync()
        {
            if (_updateApplying || _serverControlBusy) return;
            _serverControlBusy = true;
            try
            {
                await Task.Run(() => _server.Stop());
                _lastError = "";
                SetStatus("stopped");
                SetMessage("서버가 중지되었습니다");
                await RefreshStateAsync(true);
            }
            catch (Exception exc) { ShowControlError("중지 실패", exc); }
            finally { _serverControlBusy = false; }
        }

        private async Task RestartServerAsync()
        {
            if (_updateApplying || _serverControlBusy) return;
            _serverControlBusy = true;
            try
            {
                SetStatus("starting");
                SetMessage("서버를 재시작하는 중입니다");
                await Task.Run(() => _server.Stop());
                await Task.Run(() => _server.Start());
                await WaitForServerAsync();
            }
            catch (Exception exc) { ShowControlError("재시작 실패", exc); }
            finally { _serverControlBusy = false; }
        }

        private async Task WaitForServerAsync()
        {
            var deadline = DateTime.UtcNow.AddSeconds(10);
            while (DateTime.UtcNow < deadline)
            {
                var state = await TryGetStateAsync();
                if (state != null)
                {
                    _state = state;
                    _lastError = "";
                    SetStatus("running");
                    SetMessage("서버가 시작되었습니다");
                    await RefreshStateAsync(true);
                    return;
                }
                await Task.Delay(150);
            }
            throw new TimeoutException("서버가 제한 시간 안에 시작되지 않았습니다. 로그: " + _server.ErrorLogPath);
        }

        private async Task<Dictionary<string, object>> TryGetStateAsync()
        {
            try { return await _server.GetStateAsync(); }
            catch { return null; }
        }

        private async Task RotateOwnerTokenAsync()
        {
            var answer = MessageBox.Show(
                "새 OAuth 암호를 만들까요?\n\n기존 암호는 다음 서버 재시작부터 사용할 수 없습니다. " +
                "이미 발급된 OAuth 접속 토큰은 유지됩니다.",
                "OAuth 암호 갱신", MessageBoxButtons.YesNo, MessageBoxIcon.Question);
            if (answer != DialogResult.Yes) return;
            try
            {
                _ownerToken.Text = _config.RotateOwnerToken();
                _ownerVisible = false;
                _ownerToken.UseSystemPasswordChar = true;
                SetMessage("OAuth 암호를 갱신했습니다 · 다음 서버 재시작부터 적용됩니다");
            }
            catch (Exception exc) { MessageBox.Show(exc.Message, "OAuth 암호 갱신 실패", MessageBoxButtons.OK, MessageBoxIcon.Error); }
            await Task.CompletedTask;
        }

        private void ToggleOwnerToken()
        {
            _ownerVisible = !_ownerVisible;
            _ownerToken.UseSystemPasswordChar = !_ownerVisible;
            SetMessage(_ownerVisible ? "OAuth 암호를 표시했습니다" : "OAuth 암호를 숨겼습니다");
        }

        private void ToggleAutostart()
        {
            if (_loading) return;
            var wanted = _autostart.Checked;
            try
            {
                _server.SetAutostart(wanted);
                SetMessage(wanted ? "서버 자동 실행을 켰습니다" : "서버 자동 실행을 껐습니다");
            }
            catch (Exception exc)
            {
                _loading = true;
                _autostart.Checked = !wanted;
                _loading = false;
                MessageBox.Show(exc.Message, "자동 실행 설정 실패", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private void ChangeWorkProfile()
        {
            if (_loading || _workProfile.SelectedIndex < 0) return;
            var profile = _workProfile.SelectedIndex == 0 ? "fast" :
                _workProfile.SelectedIndex == 2 ? "safe" : "balanced";
            try
            {
                _config.SetWorkProfile(profile);
                SetMessage("작업 모드를 " + WorkProfileLabel(profile) +
                    "으로 저장했습니다 · 다음 서버 재시작부터 적용됩니다");
            }
            catch (Exception exc)
            {
                _loading = true;
                _workProfile.SelectedIndex = WorkProfileIndex(_config.WorkProfile);
                _loading = false;
                MessageBox.Show(exc.Message, "작업 모드 설정 실패", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        internal static int WorkProfileIndex(string profile)
        {
            return string.Equals(profile, "fast", StringComparison.OrdinalIgnoreCase) ? 0 :
                string.Equals(profile, "safe", StringComparison.OrdinalIgnoreCase) ? 2 : 1;
        }

        internal static string WorkProfileLabel(string profile)
        {
            return string.Equals(profile, "fast", StringComparison.OrdinalIgnoreCase) ? "속도 우선" :
                string.Equals(profile, "safe", StringComparison.OrdinalIgnoreCase) ? "안정성 우선" : "균형";
        }

        private async Task RunDiagnosticsAsync()
        {
            try
            {
                var report = await _server.GetDiagnosticsAsync();
                var lines = Json.Array(report, "checks").Select(item =>
                {
                    var row = Json.Map(item);
                    return (Json.Text(row, "status") == "ok" ? "정상" : "오류") + " · " +
                        Json.Text(row, "name", "-") + ": " + Json.Text(row, "detail");
                });
                var summary = "정상 " + Json.Number(report, "passed") + "개 · 오류 " + Json.Number(report, "failed") + "개";
                SetMessage("환경 점검 완료 · " + summary);
                MessageBox.Show(summary + "\n\n" + string.Join("\n", lines), "환경 점검",
                    MessageBoxButtons.OK, Json.Flag(report, "ok") ? MessageBoxIcon.Information : MessageBoxIcon.Warning);
                await RefreshStateAsync(true);
            }
            catch (Exception exc) { MessageBox.Show(exc.Message, "환경 점검 실패", MessageBoxButtons.OK, MessageBoxIcon.Error); }
        }

        private async Task ClearDiagnosticsAsync()
        {
            try
            {
                await _server.ClearDiagnosticsAsync();
                SetMessage("진단 기록을 지웠습니다");
                await RefreshStateAsync(true);
            }
            catch (Exception exc) { MessageBox.Show(exc.Message, "진단 기록 삭제 실패", MessageBoxButtons.OK, MessageBoxIcon.Error); }
        }

        private void CopySelectedDiagnostic()
        {
            if (_diagnostics.SelectedRows.Count == 0) return;
            var values = _diagnostics.SelectedRows[0].Cells.Cast<DataGridViewCell>()
                .Select(cell => Convert.ToString(cell.Value, CultureInfo.InvariantCulture));
            CopyText(string.Join(" · ", values), "진단 내용을 복사했습니다");
        }

        private void SaveDiagnosticReport()
        {
            try
            {
                var rows = _diagnostics.Rows.Cast<DataGridViewRow>()
                    .Where(row => !row.IsNewRow)
                    .Select(row => row.Cells.Cast<DataGridViewCell>()
                        .Select(cell => Convert.ToString(cell.Value, CultureInfo.InvariantCulture) ?? "")
                        .ToArray())
                    .ToArray();
                using (var dialog = new SaveFileDialog
                {
                    Title = "오류 진단 CSV 리포트 저장",
                    Filter = "CSV 파일 (*.csv)|*.csv|모든 파일 (*.*)|*.*",
                    DefaultExt = "csv",
                    AddExtension = true,
                    OverwritePrompt = true,
                    RestoreDirectory = true,
                    FileName = "webjk-diagnostics-" + DateTime.Now.ToString("yyyyMMdd-HHmmss") + ".csv"
                })
                {
                    if (dialog.ShowDialog(this) != DialogResult.OK) return;
                    DiagnosticCsv.Save(dialog.FileName, rows);
                    SetMessage("오류 진단 CSV 리포트를 저장했습니다 · " + rows.Length + "건");
                }
            }
            catch (Exception exc)
            {
                MessageBox.Show(exc.Message, "CSV 리포트 저장 실패", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private void SetAuthority(string mode)
        {
            var normalized = mode == "full" ? "full" : "compact";
            var content = "도구 모드: " + normalized + "\r\n\r\n" + AuthorityResources.Load(normalized);
            if (_authority.Text != content) _authority.Text = content;
        }

        private void ShowControlError(string title, Exception exc)
        {
            _lastError = exc.Message;
            SetStatus("error");
            SetMessage(exc.Message);
            MessageBox.Show(exc.Message, title, MessageBoxButtons.OK, MessageBoxIcon.Error);
        }

        private void SetStatus(string state)
        {
            if (state == "running") { _statusText.Text = "실행 중"; _statusDot.ForeColor = DashboardTheme.Green; }
            else if (state == "starting") { _statusText.Text = "시작 중"; _statusDot.ForeColor = DashboardTheme.Amber; }
            else if (state == "error") { _statusText.Text = "오류"; _statusDot.ForeColor = DashboardTheme.Red; }
            else { _statusText.Text = "중지됨"; _statusDot.ForeColor = Color.FromArgb(156, 163, 175); }
            if (_trayIcon != null) _trayIcon.Text = RunningVersionTitle() + " · " + _statusText.Text;
        }

        private void SetMessage(string text) { _message.Text = text; }

        private void CopyText(string text, string confirmation)
        {
            if (string.IsNullOrEmpty(text)) return;
            Clipboard.SetText(text);
            SetMessage(confirmation);
        }

        private void UpdateEndpointPreview() { _endpoint.Text = "http://127.0.0.1:" + _config.Port + "/wjk"; }

        protected override void WndProc(ref Message message)
        {
            base.WndProc(ref message);
            if (message.Msg != NativeMethods.WmNcHitTest || WindowState != FormWindowState.Normal ||
                message.Result != (IntPtr)NativeMethods.HtClient) return;

            var packed = message.LParam.ToInt64();
            var screen = new Point(unchecked((short)(packed & 0xffff)), unchecked((short)((packed >> 16) & 0xffff)));
            var point = PointToClient(screen);
            const int grip = 6;
            var left = point.X < grip;
            var right = point.X >= ClientSize.Width - grip;
            var top = point.Y < grip;
            var bottom = point.Y >= ClientSize.Height - grip;

            if (left && top) message.Result = (IntPtr)NativeMethods.HtTopLeft;
            else if (right && top) message.Result = (IntPtr)NativeMethods.HtTopRight;
            else if (left && bottom) message.Result = (IntPtr)NativeMethods.HtBottomLeft;
            else if (right && bottom) message.Result = (IntPtr)NativeMethods.HtBottomRight;
            else if (left) message.Result = (IntPtr)NativeMethods.HtLeft;
            else if (right) message.Result = (IntPtr)NativeMethods.HtRight;
            else if (top) message.Result = (IntPtr)NativeMethods.HtTop;
            else if (bottom) message.Result = (IntPtr)NativeMethods.HtBottom;
        }
    }
}
