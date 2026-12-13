using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Globalization;
using System.Linq;
using System.Runtime.InteropServices;
using System.Threading.Tasks;
using System.Windows.Forms;

namespace WebJku
{
    internal sealed class MainForm : Form
    {
        private readonly JsonStore _config;
        private readonly ServerController _server;
        private readonly Timer _timer;
        private readonly NotifyIcon _trayIcon;
        private readonly Label _statusDot = new Label();
        private readonly Label _statusText = new Label();
        private readonly TextBox _endpoint = new TextBox();
        private readonly TextBox _ownerToken = new TextBox();
        private readonly CheckBox _autostart = new CheckBox();
        private readonly ComboBox _workProfile = new ComboBox();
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

        private static readonly Color SidebarColor = Color.FromArgb(16, 110, 190);
        private static readonly Color SidebarSelectedColor = Color.FromArgb(0, 90, 158);
        private static readonly Color SidebarHoverColor = Color.FromArgb(8, 100, 174);
        private static readonly Color WorkAreaColor = Color.FromArgb(248, 248, 248);
        private static readonly Color BorderColor = Color.FromArgb(195, 203, 211);
        private static readonly Color HeaderColor = WorkAreaColor;
        private static readonly Color TextColor = Color.FromArgb(43, 49, 55);

        private const int SessionPageIndex = 0;
        private const int ConnectionPageIndex = 1;
        private const int DiagnosticPageIndex = 2;
        private const int PathPolicyPageIndex = 3;
        private const int AuthorityPageIndex = 4;
        internal const int DefaultWindowHeight = 800;
        internal const int MinimumWindowHeight = 800;
        internal const bool NewAccessRuleAllowsRead = true;
        internal const bool NewAccessRuleAllowsWrite = true;

        internal static string[] MainTabTitles()
        {
            return new[] { "채팅 세션", "접속 기록", "오류 진단", "접근 제한", "권위 문서" };
        }

        internal static bool PageShowsServerMenu(int pageIndex)
        {
            return pageIndex >= SessionPageIndex && pageIndex < AuthorityPageIndex;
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

        public MainForm()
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

            Text = "웹쫀쿠 UI";
            ClientSize = new Size(1000, DefaultWindowHeight);
            MinimumSize = new Size(900, MinimumWindowHeight);
            StartPosition = FormStartPosition.CenterScreen;
            FormBorderStyle = FormBorderStyle.None;
            Font = new Font("맑은 고딕", 9F, FontStyle.Regular, GraphicsUnit.Point);
            BackColor = WorkAreaColor;
            try { Icon = Icon.ExtractAssociatedIcon(Application.ExecutablePath); } catch { }

            BuildLayout();
            LoadSettings();

            _trayIcon = CreateTrayIcon();

            _timer = new Timer { Interval = 5000 };
            _timer.Tick += async (sender, args) => await RefreshStateAsync();
            _timer.Start();
            Shown += async (sender, args) =>
            {
                UpdateWindowShape();
                await RefreshStateAsync(true);
                await CheckForUpdateAsync(false);
            };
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

        private NotifyIcon CreateTrayIcon()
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
                Text = "웹쫀쿠 UI",
                ContextMenuStrip = menu,
                Visible = true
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
                        if (manual) SetMessage("최신 버전입니다.");
                        return;
                    }
                    var confirm = MessageBox.Show(this,
                        "웹쫀쿠 " + release.Version.ToString(3) + " 업데이트가 있습니다.\n" +
                        "GitHub 공식 릴리스의 SHA-256을 확인한 뒤 실행 파일을 갱신합니다.\n" +
                        "서명되지 않은 배포본일 수 있습니다.\n" +
                        "설치 후 UI와 서버가 자동 재시작되며 연결이 잠시 끊어집니다. 설치하시겠습니까?",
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
                            () => _server.StopForUpdateAsync(server),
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
                if ((manual || activationAttempted) && !IsDisposed && !Disposing) ShowControlError("업데이트 실패", error);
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

        private void BuildLayout()
        {
            var window = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0),
                Padding = new Padding(0),
                ColumnCount = 1,
                RowCount = 2,
                BackColor = WorkAreaColor
            };
            window.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            window.RowStyles.Add(new RowStyle(SizeType.Absolute, 31));
            window.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            Controls.Add(window);
            window.Controls.Add(BuildTitleBar(), 0, 0);

            var shell = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0),
                Padding = new Padding(0),
                ColumnCount = 2,
                RowCount = 1,
                BackColor = WorkAreaColor
            };
            shell.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 190));
            shell.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            shell.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            window.Controls.Add(shell, 0, 1);

            shell.Controls.Add(BuildNavigation(), 0, 0);

            var root = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                Padding = new Padding(26, 42, 26, 12),
                Margin = new Padding(0),
                ColumnCount = 1,
                RowCount = 6,
                BackColor = WorkAreaColor
            };
            _rootLayout = root;
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 48));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 48));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 60));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
            root.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 28));
            shell.Controls.Add(root, 1, 0);

            _pageTitle.Text = MainTabTitles()[0];
            _pageTitle.AutoSize = true;
            _pageTitle.ForeColor = TextColor;
            _pageTitle.Font = new Font("맑은 고딕", 17F, FontStyle.Bold);
            _pageTitle.Anchor = AnchorStyles.Left;
            var contentHeader = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, Margin = new Padding(0), BackColor = WorkAreaColor };
            contentHeader.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            contentHeader.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            _summary.AutoSize = true;
            _summary.Anchor = AnchorStyles.Right;
            _summary.ForeColor = Color.FromArgb(99, 107, 116);
            contentHeader.Controls.Add(_pageTitle, 0, 0);
            contentHeader.Controls.Add(_summary, 1, 0);
            root.Controls.Add(contentHeader, 0, 0);

            var endpointRow = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 3, BackColor = WorkAreaColor };
            _endpointRow = endpointRow;
            endpointRow.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 82));
            endpointRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            endpointRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            endpointRow.Controls.Add(LabelFor("로컬 주소"), 0, 0);
            _endpoint.ReadOnly = true;
            _endpoint.BackColor = Color.White;
            _endpoint.BorderStyle = BorderStyle.None;
            _endpoint.Font = new Font("맑은 고딕", 9.5F, FontStyle.Regular);
            _endpoint.AutoSize = false;
            var endpointInput = FlatInputFor(_endpoint);
            endpointInput.Margin = new Padding(8, 0, 8, 0);
            endpointRow.Controls.Add(endpointInput, 1, 0);
            var copyEndpoint = ButtonFor("복사", (sender, args) => CopyText(_endpoint.Text, "로컬 주소를 복사했습니다"));
            endpointRow.Controls.Add(copyEndpoint, 2, 0);
            root.Controls.Add(endpointRow, 0, 1);

            var oauth = new Panel { Dock = DockStyle.Fill, BorderStyle = BorderStyle.None, Padding = new Padding(0, 2, 0, 6), BackColor = WorkAreaColor };
            _oauthPanel = oauth;
            var oauthRow = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 5, RowCount = 1, Margin = new Padding(0), BackColor = WorkAreaColor };
            oauthRow.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 82));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            oauthRow.Controls.Add(LabelFor("OAuth 암호"), 0, 0);
            _ownerToken.Dock = DockStyle.Fill;
            _ownerToken.ReadOnly = true;
            _ownerToken.BackColor = Color.White;
            _ownerToken.BorderStyle = BorderStyle.None;
            _ownerToken.Font = new Font("맑은 고딕", 9.5F, FontStyle.Regular);
            _ownerToken.UseSystemPasswordChar = true;
            _ownerToken.AutoSize = false;
            var ownerInput = FlatInputFor(_ownerToken);
            ownerInput.Margin = new Padding(8, 0, 8, 0);
            oauthRow.Controls.Add(ownerInput, 1, 0);
            var refreshOwnerToken = ButtonFor("갱신", async (sender, args) => await RotateOwnerTokenAsync());
            ConfigureOAuthRefreshToolTip(refreshOwnerToken);
            oauthRow.Controls.Add(refreshOwnerToken, 2, 0);
            oauthRow.Controls.Add(ButtonFor("표시", (sender, args) => ToggleOwnerToken()), 3, 0);
            oauthRow.Controls.Add(ButtonFor("복사", (sender, args) => CopyText(_ownerToken.Text, "OAuth 암호를 클립보드에 복사했습니다")), 4, 0);
            oauth.Controls.Add(oauthRow);
            root.Controls.Add(oauth, 0, 2);

            var buttons = new FlowLayoutPanel { Dock = DockStyle.Fill, FlowDirection = FlowDirection.LeftToRight, WrapContents = false, Margin = new Padding(0), BackColor = WorkAreaColor };
            buttons.Controls.Add(ButtonFor("시작", async (sender, args) => await StartServerAsync()));
            buttons.Controls.Add(ButtonFor("중지", async (sender, args) => await StopServerAsync()));
            buttons.Controls.Add(ButtonFor("재시작", async (sender, args) => await RestartServerAsync()));
            _workProfile.DropDownStyle = ComboBoxStyle.DropDownList;
            _workProfile.Dock = DockStyle.Fill;
            _workProfile.FlatStyle = FlatStyle.Flat;
            _workProfile.BackColor = Color.White;
            _workProfile.ForeColor = TextColor;
            _workProfile.Font = new Font("맑은 고딕", 9.5F, FontStyle.Regular);
            _workProfile.DrawMode = DrawMode.OwnerDrawFixed;
            _workProfile.ItemHeight = 24;
            _workProfile.Margin = new Padding(0);
            _workProfile.DrawItem += DrawWorkProfileItem;
            _workProfile.Items.AddRange(new object[] { "속도 우선", "균형", "안정성 우선" });
            _workProfile.SelectedIndexChanged += (sender, args) => ChangeWorkProfile();
            var workProfileFrame = new FlatInputPanel(BorderColor, new Padding(1))
            {
                Size = new Size(112, 32),
                MinimumSize = new Size(112, 32),
                Margin = new Padding(3, 2, 3, 2)
            };
            workProfileFrame.Controls.Add(_workProfile);
            ConfigureWorkProfileToolTip(workProfileFrame);
            buttons.Controls.Add(workProfileFrame);
            _autostart.Text = "윈도우 시작 시 서버 자동 실행";
            _autostart.AutoSize = true;
            _autostart.BackColor = WorkAreaColor;
            _autostart.Margin = new Padding(6, 7, 0, 0);
            _autostart.CheckedChanged += (sender, args) => ToggleAutostart();
            buttons.Controls.Add(_autostart);
            var controls = BuildServerCommandRow(buttons, async (sender, args) => await CheckForUpdateAsync(true), out _updateButton);
            _serverControls = controls;
            root.Controls.Add(controls, 0, 3);

            for (var index = 0; index < _pages.Length; index++)
                _pages[index] = new Panel { Dock = DockStyle.Fill, Padding = new Padding(0), BackColor = WorkAreaColor };
            BuildSessionTab(_pages[SessionPageIndex]);
            BuildConnectionTab(_pages[ConnectionPageIndex]);
            BuildDiagnosticTab(_pages[DiagnosticPageIndex]);
            BuildPathPolicyTab(_pages[PathPolicyPageIndex]);
            BuildAuthorityTab(_pages[AuthorityPageIndex]);
            _pageHost.Dock = DockStyle.Fill;
            _pageHost.Margin = new Padding(0, 8, 0, 0);
            _pageHost.BackColor = WorkAreaColor;
            foreach (var page in _pages) _pageHost.Controls.Add(page);
            root.Controls.Add(_pageHost, 0, 4);

            _message.Text = "준비됨";
            _message.AutoEllipsis = true;
            _message.Dock = DockStyle.Fill;
            _message.TextAlign = ContentAlignment.MiddleLeft;
            _message.ForeColor = Color.FromArgb(99, 107, 116);
            _message.BackColor = WorkAreaColor;
            root.Controls.Add(_message, 0, 5);

            SelectPage(0);
        }

        // Right edge and margin match the Copy button above the server controls.
        internal static TableLayoutPanel BuildServerCommandRow(FlowLayoutPanel buttons, EventHandler action, out Button update)
        {
            var controls = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(3),
                ColumnCount = 2,
                RowCount = 1,
                BackColor = WorkAreaColor
            };
            controls.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            controls.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            controls.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            foreach (Control button in buttons.Controls)
                if (!(button is CheckBox))
                {
                    button.Margin = new Padding(1, 2, 1, 2);
                    // Preserve room for the startup checkbox at the minimum window width.
                    if (button is Button)
                    {
                        int width = Math.Max(76, TextRenderer.MeasureText(button.Text, button.Font).Width + 22);
                        button.MinimumSize = new Size(width, 32);
                        button.Size = new Size(width, 32);
                    }
                }
            update = ButtonFor("업데이트", action);
            update.Name = "updateButton";
            update.AccessibleName = "업데이트 확인";
            controls.Controls.Add(buttons, 0, 0);
            controls.Controls.Add(update, 1, 0);
            return controls;
        }

        private Control BuildTitleBar()
        {
            var titleBar = new Panel
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0),
                Padding = new Padding(0),
                BackColor = WorkAreaColor,
                Font = new Font("맑은 고딕", 8.5F, FontStyle.Regular)
            };
            var sidebarCap = new Panel
            {
                Dock = DockStyle.Left,
                Width = 190,
                Margin = new Padding(0),
                BackColor = SidebarColor
            };
            var controls = new FlowLayoutPanel
            {
                Dock = DockStyle.Right,
                Width = 92,
                Margin = new Padding(0),
                Padding = new Padding(0),
                FlowDirection = FlowDirection.RightToLeft,
                WrapContents = false,
                BackColor = WorkAreaColor
            };
            var close = CaptionButton("\uE8BB", true, (sender, args) => Close());
            var minimize = CaptionButton("\uE921", false, (sender, args) => WindowState = FormWindowState.Minimized);
            controls.Controls.Add(close);
            controls.Controls.Add(minimize);
            titleBar.Controls.Add(sidebarCap);
            titleBar.Controls.Add(controls);

            titleBar.Paint += (sender, args) =>
            {
                var titleBounds = new Rectangle(223, 0, Math.Max(0, titleBar.ClientSize.Width - 223 - controls.Width), titleBar.ClientSize.Height);
                TextRenderer.DrawText(args.Graphics, "🍪  웹쫀쿠 UI", titleBar.Font, titleBounds, TextColor,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            };

            titleBar.MouseDown += DragWindow;
            sidebarCap.MouseDown += DragWindow;
            titleBar.DoubleClick += (sender, args) => ToggleMaximize();
            sidebarCap.DoubleClick += (sender, args) => ToggleMaximize();
            return titleBar;
        }

        private static Button CaptionButton(string glyph, bool closeButton, EventHandler action)
        {
            var button = new Button
            {
                Text = glyph,
                Size = new Size(46, 31),
                Margin = new Padding(0),
                Padding = new Padding(0),
                FlatStyle = FlatStyle.Flat,
                BackColor = WorkAreaColor,
                ForeColor = TextColor,
                Font = new Font("Segoe MDL2 Assets", 9F, FontStyle.Regular),
                TextAlign = ContentAlignment.MiddleCenter,
                UseVisualStyleBackColor = false,
                TabStop = false
            };
            button.FlatAppearance.BorderSize = 0;
            button.FlatAppearance.MouseOverBackColor = closeButton
                ? Color.FromArgb(232, 17, 35)
                : Color.FromArgb(229, 229, 229);
            button.FlatAppearance.MouseDownBackColor = closeButton
                ? Color.FromArgb(200, 12, 28)
                : Color.FromArgb(210, 210, 210);
            if (closeButton)
            {
                button.MouseEnter += (sender, args) => button.ForeColor = Color.White;
                button.MouseLeave += (sender, args) => button.ForeColor = TextColor;
            }
            button.Click += action;
            return button;
        }

        private void ToggleMaximize()
        {
            WindowState = WindowState == FormWindowState.Maximized
                ? FormWindowState.Normal
                : FormWindowState.Maximized;
        }

        private void UpdateWindowShape()
        {
            if (!IsHandleCreated || IsDisposed) return;
            NativeMethods.EnableRoundedCorners(Handle);
            var previous = Region;
            if (WindowState == FormWindowState.Maximized || ClientSize.Width < 16 || ClientSize.Height < 16)
            {
                Region = null;
                if (previous != null) previous.Dispose();
                return;
            }

            const int radius = 9;
            var diameter = radius * 2;
            using (var path = new GraphicsPath())
            {
                path.AddArc(0, 0, diameter, diameter, 180, 90);
                path.AddArc(ClientSize.Width - diameter, 0, diameter, diameter, 270, 90);
                path.AddArc(ClientSize.Width - diameter, ClientSize.Height - diameter, diameter, diameter, 0, 90);
                path.AddArc(0, ClientSize.Height - diameter, diameter, diameter, 90, 90);
                path.CloseFigure();
                Region = new Region(path);
            }
            if (previous != null) previous.Dispose();
        }

        private void DragWindow(object sender, MouseEventArgs args)
        {
            if (args.Button != MouseButtons.Left) return;
            NativeMethods.ReleaseCapture();
            NativeMethods.SendMessage(Handle, NativeMethods.WmNcLeftButtonDown,
                (IntPtr)NativeMethods.HtCaption, IntPtr.Zero);
        }

        private Panel BuildNavigation()
        {
            var sidebar = new Panel { Dock = DockStyle.Fill, BackColor = SidebarColor, Margin = new Padding(0) };
            var layout = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                BackColor = SidebarColor,
                Margin = new Padding(0),
                Padding = new Padding(0),
                ColumnCount = 1,
                RowCount = 3
            };
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 92));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 78));
            sidebar.Controls.Add(layout);

            var brand = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0),
                Padding = new Padding(20, 0, 8, 0),
                ColumnCount = 2,
                RowCount = 1,
                BackColor = SidebarColor
            };
            brand.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 28));
            brand.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            brand.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            var cookieIcon = new PictureBox
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0),
                BackColor = SidebarColor,
                SizeMode = PictureBoxSizeMode.Zoom,
                Image = Icon == null ? null : Icon.ToBitmap()
            };
            var brandText = new Label
            {
                Text = "웹쫀쿠",
                Dock = DockStyle.Fill,
                Margin = new Padding(0),
                Padding = new Padding(6, 0, 0, 0),
                TextAlign = ContentAlignment.MiddleLeft,
                ForeColor = Color.White,
                Font = new Font("맑은 고딕", 12F, FontStyle.Bold),
                BackColor = SidebarColor
            };
            brand.Controls.Add(cookieIcon, 0, 0);
            brand.Controls.Add(brandText, 1, 0);
            brand.MouseDown += DragWindow;
            cookieIcon.MouseDown += DragWindow;
            brandText.MouseDown += DragWindow;
            layout.Controls.Add(brand, 0, 0);

            var menu = new FlowLayoutPanel
            {
                Dock = DockStyle.Fill,
                FlowDirection = FlowDirection.TopDown,
                WrapContents = false,
                Margin = new Padding(0),
                Padding = new Padding(0),
                BackColor = SidebarColor
            };
            var glyphs = new[] { "▣", "↔", "⚠", "⌂", "▤" };
            var titles = MainTabTitles();
            for (var index = 0; index < titles.Length; index++)
            {
                var pageIndex = index;
                var button = new Button
                {
                    Text = glyphs[index] + "   " + titles[index],
                    Width = 190,
                    Height = 46,
                    Margin = new Padding(0),
                    Padding = new Padding(20, 0, 0, 0),
                    TextAlign = ContentAlignment.MiddleLeft,
                    FlatStyle = FlatStyle.Flat,
                    BackColor = SidebarColor,
                    ForeColor = Color.White,
                    Font = new Font("맑은 고딕", 9F, FontStyle.Regular),
                    Cursor = Cursors.Hand,
                    UseVisualStyleBackColor = false,
                    TabStop = false
                };
                button.FlatAppearance.BorderSize = 0;
                button.FlatAppearance.MouseOverBackColor = SidebarHoverColor;
                button.FlatAppearance.MouseDownBackColor = SidebarSelectedColor;
                button.Click += (sender, args) => SelectPage(pageIndex);
                _navigationButtons.Add(button);
                menu.Controls.Add(button);
            }
            layout.Controls.Add(menu, 0, 1);

            var status = new TableLayoutPanel
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0),
                Padding = new Padding(16, 8, 10, 8),
                ColumnCount = 2,
                RowCount = 2,
                BackColor = Color.FromArgb(24, 112, 177)
            };
            status.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 26));
            status.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            status.RowStyles.Add(new RowStyle(SizeType.Absolute, 21));
            status.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            var caption = new Label
            {
                Text = "서버 상태",
                Dock = DockStyle.Fill,
                ForeColor = Color.FromArgb(214, 234, 248),
                Font = new Font("맑은 고딕", 8F),
                TextAlign = ContentAlignment.MiddleLeft
            };
            status.Controls.Add(caption, 0, 0);
            status.SetColumnSpan(caption, 2);
            _statusDot.Text = "●";
            _statusDot.AutoSize = false;
            _statusDot.ForeColor = Color.FromArgb(200, 210, 220);
            _statusDot.Font = new Font("Segoe UI Symbol", 12F, FontStyle.Bold);
            _statusDot.Dock = DockStyle.Fill;
            _statusDot.Margin = new Padding(0);
            _statusDot.TextAlign = ContentAlignment.MiddleCenter;
            _statusText.Text = "중지됨";
            _statusText.Dock = DockStyle.Fill;
            _statusText.ForeColor = Color.White;
            _statusText.Font = new Font("맑은 고딕", 9.5F, FontStyle.Bold);
            _statusText.TextAlign = ContentAlignment.MiddleLeft;
            status.Controls.Add(_statusDot, 0, 1);
            status.Controls.Add(_statusText, 1, 1);
            layout.Controls.Add(status, 0, 2);
            return sidebar;
        }

        private void SelectPage(int index)
        {
            if (index < 0 || index >= _pages.Length || _pages[index] == null) return;
            _selectedPageIndex = index;
            _pageTitle.Text = MainTabTitles()[index];
            UpdateServerMenuVisibility(PageShowsServerMenu(index));
            for (var pageIndex = 0; pageIndex < _pages.Length; pageIndex++)
            {
                _pages[pageIndex].Visible = pageIndex == index;
                if (pageIndex < _navigationButtons.Count)
                    _navigationButtons[pageIndex].BackColor = pageIndex == index ? SidebarSelectedColor : SidebarColor;
            }
            _pages[index].BringToFront();
            RenderSelectedTab();
        }

        private void UpdateServerMenuVisibility(bool visible)
        {
            if (_rootLayout == null) return;
            _endpointRow.Visible = visible;
            _oauthPanel.Visible = visible;
            _serverControls.Visible = visible;
            _rootLayout.RowStyles[1].Height = visible ? 48 : 0;
            _rootLayout.RowStyles[2].Height = visible ? 60 : 0;
            _rootLayout.RowStyles[3].Height = visible ? 44 : 0;
            _summary.Visible = _selectedPageIndex != AuthorityPageIndex;
        }

        private void BuildDiagnosticTab(Control tab)
        {
            var layout = new TableLayoutPanel { Dock = DockStyle.Fill, RowCount = 2, ColumnCount = 1, BackColor = WorkAreaColor };
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 48));
            layout.Controls.Add(FlatBoxFor(_diagnostics), 0, 0);
            var buttons = new FlowLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(0, 6, 0, 2), WrapContents = false, BackColor = WorkAreaColor };
            buttons.Controls.Add(ButtonFor("점검", async (sender, args) => await RunDiagnosticsAsync()));
            buttons.Controls.Add(ButtonFor("CSV 저장", (sender, args) => SaveDiagnosticReport()));
            buttons.Controls.Add(ButtonFor("복사", (sender, args) => CopySelectedDiagnostic()));
            buttons.Controls.Add(ButtonFor("지우기", async (sender, args) => await ClearDiagnosticsAsync()));
            layout.Controls.Add(buttons, 0, 1);
            tab.Controls.Add(layout);
        }

        private void BuildSessionTab(Control tab)
        {
            tab.Controls.Add(FlatBoxFor(_sessions));
        }

        private void BuildConnectionTab(Control tab)
        {
            tab.Controls.Add(FlatBoxFor(_connections));
        }

        private void BuildPathPolicyTab(Control tab)
        {
            var layout = new TableLayoutPanel { Dock = DockStyle.Fill, RowCount = 3, ColumnCount = 1, BackColor = WorkAreaColor };
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 62));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 48));
            var help = new Label
            {
                Dock = DockStyle.Fill,
                Text = "목록 밖의 경로는 항상 허용합니다. 새 항목은 읽기·쓰기가 모두 허용되며, 추가한 경로와 그 하위에서 제한할 권한의 체크를 끕니다. 둘 다 끄면 완전히 차단하고, 중첩 경로는 가장 구체적인 규칙이 우선합니다.",
                ForeColor = Color.FromArgb(75, 83, 91),
                BackColor = WorkAreaColor,
                TextAlign = ContentAlignment.MiddleLeft,
                AutoEllipsis = true
            };
            layout.Controls.Add(help, 0, 0);
            layout.Controls.Add(FlatBoxFor(_pathRules), 0, 1);
            var buttons = new FlowLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(0, 6, 0, 2), WrapContents = false, BackColor = WorkAreaColor };
            buttons.Controls.Add(ButtonFor("폴더 추가", (sender, args) => AddPathRule()));
            buttons.Controls.Add(ButtonFor("선택 삭제", (sender, args) => RemovePathRule()));
            buttons.Controls.Add(ButtonFor("저장 및 서버 재시작", async (sender, args) => await SavePathRulesAsync()));
            layout.Controls.Add(buttons, 0, 2);
            tab.Controls.Add(layout);
        }

        private void AddPathRule()
        {
            using (var dialog = new FolderBrowserDialog { Description = "접근을 제한할 디렉터리를 선택하세요", ShowNewFolderButton = false })
            {
                if (dialog.ShowDialog(this) != DialogResult.OK) return;
                var path = System.IO.Path.GetFullPath(dialog.SelectedPath);
                foreach (DataGridViewRow row in _pathRules.Rows)
                {
                    if (string.Equals(Convert.ToString(row.Cells[0].Value), path, StringComparison.OrdinalIgnoreCase))
                    {
                        row.Selected = true;
                        SetMessage("이미 추가된 경로입니다");
                        return;
                    }
                }
                _pathRules.Rows.Add(path, NewAccessRuleAllowsRead, NewAccessRuleAllowsWrite);
                SetMessage("접근 제한을 추가했습니다. 제한할 권한의 체크를 끈 뒤 저장하세요");
            }
        }

        private void RemovePathRule()
        {
            if (_pathRules.SelectedRows.Count == 0) { SetMessage("삭제할 경로를 선택해 주세요"); return; }
            _pathRules.Rows.Remove(_pathRules.SelectedRows[0]);
            SetMessage("접근 제한을 목록에서 제거했습니다. 저장하면 적용됩니다");
        }

        private async Task SavePathRulesAsync()
        {
            try
            {
                _pathRules.EndEdit();
                var rules = _pathRules.Rows.Cast<DataGridViewRow>().Where(row => !row.IsNewRow).Select(row => new PathAccessRule
                {
                    Path = Convert.ToString(row.Cells[0].Value, CultureInfo.InvariantCulture),
                    Read = Convert.ToBoolean(row.Cells[1].Value ?? false, CultureInfo.InvariantCulture),
                    Write = Convert.ToBoolean(row.Cells[2].Value ?? false, CultureInfo.InvariantCulture)
                }).ToArray();
                _config.SetPathRules(rules);
                SetMessage("접근 제한을 저장했습니다. 서버를 재시작합니다");
                await RestartServerAsync();
            }
            catch (Exception exc) { ShowControlError("접근 제한 저장 실패", exc); }
        }

        private void LoadPathRules()
        {
            ReplaceRows(_pathRules, _config.GetPathRules().Select(rule => new object[] { rule.Path, rule.Read, rule.Write }));
        }

        private void BuildAuthorityTab(Control tab)
        {
            var layout = new TableLayoutPanel { Dock = DockStyle.Fill, RowCount = 2, ColumnCount = 1, BackColor = WorkAreaColor };
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 30));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.Controls.Add(new Label
            {
                Text = "웹쫀쿠가 MCP 클라이언트에 전달하는 기본 권위 문서입니다. 읽기 전용입니다.",
                Dock = DockStyle.Fill,
                TextAlign = ContentAlignment.MiddleLeft
            }, 0, 0);
            _authority.Dock = DockStyle.Fill;
            _authority.ReadOnly = true;
            _authority.BackColor = SystemColors.Window;
            _authority.BorderStyle = BorderStyle.None;
            _authority.Font = new Font("맑은 고딕", 10F);
            var authorityFrame = new FlatInputPanel(BorderColor, new Padding(1))
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0)
            };
            authorityFrame.Controls.Add(_authority);
            layout.Controls.Add(authorityFrame, 0, 1);
            tab.Controls.Add(layout);
        }

        private void LoadSettings()
        {
            _ownerToken.Text = _config.OwnerToken;
            _workProfile.SelectedIndex = WorkProfileIndex(_config.WorkProfile);
            try { _autostart.Checked = _server.IsAutostartEnabled(); }
            catch { _autostart.Checked = _config.Autostart; }
            UpdateEndpointPreview();
            SetAuthority("compact");
            LoadPathRules();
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
                if (state == null)
                {
                    SetStatus(string.IsNullOrEmpty(_lastError) ? "stopped" : "error");
                    _summary.Text = "서버 연결 없음";
                }
                else
                {
                    _lastError = "";
                    SetStatus("running");
                    _summary.Text = StateSummary(state);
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
                RenderDiagnostics(Json.Array(_state, "diagnostic_events"));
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

        internal static string WorkProfileHelpText()
        {
            return "작업 모드 안내\n\n" +
                "속도 우선\n" +
                "대량의 독립적인 읽기·검색을 한 번에 처리해 GPT와 MCP 사이의 왕복 호출 수를 줄입니다. " +
                "큰 프로젝트 탐색이나 반복 조회가 많은 작업에 유리합니다.\n" +
                "일괄 처리: 최대 64개 · 동시 8개 · 기본 60,000자 · 최대 80,000자\n\n" +
                "균형 · 권장\n" +
                "대부분의 로컬 개발 작업에 권장하는 기본 모드입니다. 호출 수를 충분히 줄이면서 한 번의 응답이 지나치게 커지지 않도록 조정했습니다.\n" +
                "일괄 처리: 최대 32개 · 동시 4개 · 기본 48,000자 · 최대 64,000자\n\n" +
                "안정성 우선\n" +
                "작은 묶음으로 처리해 한 번의 결과 크기와 로컬 자원 사용 폭을 줄입니다. " +
                "대형 파일이나 변동이 많은 작업을 보수적으로 다룰 때 적합합니다.\n" +
                "일괄 처리: 최대 10개 · 동시 1개 · 기본 20,000자 · 최대 30,000자\n\n" +
                "공통 안전장치\n" +
                "원자적 저장, 안전한 되돌리기, AGENTS.md 지침 확인, 패치 사전 검증은 모든 모드에서 동일하게 유지됩니다.";
        }

        internal static string OAuthRefreshHelpText()
        {
            return "OAuth 암호 갱신\n\n" +
                "1. 새 암호 생성·저장\n" +
                "갱신하면 새 소유자 암호를 만들어 설정 파일에 즉시 저장합니다. 실행 중인 서버에는 아직 기존 암호가 적용되어 있습니다.\n\n" +
                "2. 서버 재시작\n" +
                "상단의 재시작 버튼으로 서버를 다시 시작하면 새 암호가 OAuth 연결 승인 페이지에 적용됩니다.\n\n" +
                "3. 다음 연결 승인\n" +
                "새 ChatGPT/MCP 클라이언트를 연결하거나 다시 승인할 때 표시·복사한 새 암호를 웹쫀쿠 연결 승인 페이지에 입력합니다.\n\n" +
                "기존 연결\n" +
                "이미 발급된 OAuth 접속 토큰은 유지되므로 정상적으로 연결되어 있는 클라이언트는 보통 다시 연결할 필요가 없습니다.";
        }

        private void ConfigureOAuthRefreshToolTip(Control button)
        {
            var text = OAuthRefreshHelpText();
            _oauthRefreshToolTip.OwnerDraw = true;
            _oauthRefreshToolTip.InitialDelay = 450;
            _oauthRefreshToolTip.ReshowDelay = 100;
            _oauthRefreshToolTip.AutoPopDelay = 14000;
            _oauthRefreshToolTip.ShowAlways = true;
            _oauthRefreshToolTip.UseAnimation = false;
            _oauthRefreshToolTip.UseFading = false;
            _oauthRefreshToolTip.Popup += (sender, args) =>
                args.ToolTipSize = new Size(540, MeasureOAuthRefreshToolTipHeight(540));
            _oauthRefreshToolTip.Draw += (sender, args) =>
            {
                args.Graphics.FillRectangle(Brushes.White, args.Bounds);
                using (var pen = new Pen(BorderColor))
                    args.Graphics.DrawRectangle(pen, 0, 0, Math.Max(0, args.Bounds.Width - 1), Math.Max(0, args.Bounds.Height - 1));
                DrawOAuthRefreshToolTip(args.Graphics, args.Bounds);
            };
            _oauthRefreshToolTip.SetToolTip(button, text);
        }

        private static void DrawOAuthRefreshToolTip(Graphics graphics, Rectangle bounds)
        {
            const TextFormatFlags flags = TextFormatFlags.Left | TextFormatFlags.Top |
                TextFormatFlags.NoPrefix | TextFormatFlags.WordBreak;
            using (var titleFont = new Font("맑은 고딕", 10.5F, FontStyle.Bold))
            using (var headingFont = new Font("맑은 고딕", 9.5F, FontStyle.Bold))
            using (var bodyFont = new Font("맑은 고딕", 9.5F, FontStyle.Regular))
            using (var separator = new Pen(BorderColor))
            {
                var content = new Rectangle(bounds.Left + 14, bounds.Top + 12, bounds.Width - 28, bounds.Height - 24);
                TextRenderer.DrawText(graphics, "OAuth 암호 갱신", titleFont,
                    new Rectangle(content.Left + 2, content.Top, content.Width, 24), SidebarColor,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                graphics.DrawLine(separator, content.Left, content.Top + 29, content.Right, content.Top + 29);

                var y = content.Top + 38;
                DrawOAuthRefreshStep(graphics, content.Left, ref y, content.Width,
                    "1", "새 암호 생성·저장",
                    "새 소유자 암호를 만들고 설정 파일에 즉시 저장합니다. 실행 중인 서버는 아직 기존 암호를 사용합니다.",
                    headingFont, bodyFont, flags);
                DrawOAuthRefreshStep(graphics, content.Left, ref y, content.Width,
                    "2", "서버 재시작",
                    "상단의 재시작 버튼으로 서버를 다시 시작하면 새 암호가 OAuth 연결 승인 페이지에 적용됩니다.",
                    headingFont, bodyFont, flags);
                DrawOAuthRefreshStep(graphics, content.Left, ref y, content.Width,
                    "3", "다음 연결 승인",
                    "새 ChatGPT/MCP 연결 또는 재승인 때 표시·복사한 새 암호를 웹쫀쿠 연결 승인 페이지에 입력합니다.",
                    headingFont, bodyFont, flags);

                var noteText =
                    "이미 발급된 OAuth 접속 토큰은 그대로 유효하므로 정상 연결 중인 클라이언트는 보통 다시 연결할 필요가 없습니다.";
                var noteTextHeight = MeasureWrappedTextHeight(noteText, bodyFont, content.Width - 20);
                var noteHeight = 31 + noteTextHeight + 9;
                var note = new Rectangle(content.Left, y + 4, content.Width, noteHeight);
                using (var background = new SolidBrush(Color.FromArgb(239, 247, 252)))
                using (var border = new Pen(Color.FromArgb(160, 202, 229)))
                {
                    graphics.FillRectangle(background, note);
                    graphics.DrawRectangle(border, note.Left, note.Top, note.Width - 1, note.Height - 1);
                }
                TextRenderer.DrawText(graphics, "기존 연결은 유지됩니다", headingFont,
                    new Rectangle(note.Left + 10, note.Top + 6, note.Width - 20, 20), SidebarSelectedColor,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                TextRenderer.DrawText(graphics, noteText, bodyFont,
                    new Rectangle(note.Left + 10, note.Top + 29, note.Width - 20, noteTextHeight),
                    TextColor, flags);
            }
        }

        internal static int MeasureOAuthRefreshToolTipHeight(int width)
        {
            using (var bodyFont = new Font("맑은 고딕", 9.5F, FontStyle.Regular))
            {
                var contentWidth = Math.Max(120, width - 28);
                var descriptionWidth = Math.Max(80, contentWidth - 49);
                var height = 12 + 38;
                height += MeasureOAuthRefreshStepHeight(
                    "새 소유자 암호를 만들고 설정 파일에 즉시 저장합니다. 실행 중인 서버는 아직 기존 암호를 사용합니다.",
                    bodyFont, descriptionWidth) + 7;
                height += MeasureOAuthRefreshStepHeight(
                    "상단의 재시작 버튼으로 서버를 다시 시작하면 새 암호가 OAuth 연결 승인 페이지에 적용됩니다.",
                    bodyFont, descriptionWidth) + 7;
                height += MeasureOAuthRefreshStepHeight(
                    "새 ChatGPT/MCP 연결 또는 재승인 때 표시·복사한 새 암호를 웹쫀쿠 연결 승인 페이지에 입력합니다.",
                    bodyFont, descriptionWidth) + 7;

                var noteText =
                    "이미 발급된 OAuth 접속 토큰은 그대로 유효하므로 정상 연결 중인 클라이언트는 보통 다시 연결할 필요가 없습니다.";
                var noteTextHeight = MeasureWrappedTextHeight(noteText, bodyFont, contentWidth - 20);
                height += 4 + 31 + noteTextHeight + 9;
                return height + 12;
            }
        }

        private static int MeasureOAuthRefreshStepHeight(string description, Font bodyFont, int width)
        {
            return 31 + MeasureWrappedTextHeight(description, bodyFont, width) + 8;
        }

        private static int MeasureWrappedTextHeight(string text, Font font, int width)
        {
            const TextFormatFlags flags = TextFormatFlags.Left | TextFormatFlags.Top |
                TextFormatFlags.NoPrefix | TextFormatFlags.WordBreak;
            var measured = TextRenderer.MeasureText(text, font,
                new Size(Math.Max(1, width), 2000), flags);
            return Math.Max(font.Height, measured.Height) + 2;
        }

        private static void DrawOAuthRefreshStep(Graphics graphics, int left, ref int y, int width,
            string number, string title, string description, Font headingFont, Font bodyFont,
            TextFormatFlags flags)
        {
            var descriptionHeight = MeasureWrappedTextHeight(description, bodyFont, width - 49);
            var height = 31 + descriptionHeight + 8;
            var box = new Rectangle(left, y, width, height);
            using (var background = new SolidBrush(Color.FromArgb(250, 251, 252)))
            using (var border = new Pen(BorderColor))
            using (var badge = new SolidBrush(SidebarColor))
            {
                graphics.FillRectangle(background, box);
                graphics.DrawRectangle(border, box.Left, box.Top, box.Width - 1, box.Height - 1);
                graphics.FillEllipse(badge, box.Left + 9, box.Top + 8, 22, 22);
            }
            using (var badgeFont = new Font("맑은 고딕", 8.5F, FontStyle.Bold))
                TextRenderer.DrawText(graphics, number, badgeFont,
                    new Rectangle(box.Left + 9, box.Top + 8, 22, 22), Color.White,
                    TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            TextRenderer.DrawText(graphics, title, headingFont,
                new Rectangle(box.Left + 39, box.Top + 7, box.Width - 49, 21), TextColor,
                TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            TextRenderer.DrawText(graphics, description, bodyFont,
                new Rectangle(box.Left + 39, box.Top + 29, box.Width - 49, descriptionHeight),
                Color.FromArgb(89, 97, 105), flags);
            y += height + 7;
        }

        private void ConfigureWorkProfileToolTip(Control frame)
        {
            var text = WorkProfileHelpText();
            _workProfileToolTip.OwnerDraw = true;
            _workProfileToolTip.InitialDelay = 450;
            _workProfileToolTip.ReshowDelay = 100;
            _workProfileToolTip.AutoPopDelay = 12000;
            _workProfileToolTip.ShowAlways = true;
            _workProfileToolTip.UseAnimation = false;
            _workProfileToolTip.UseFading = false;
            _workProfileToolTip.Popup += (sender, args) =>
            {
                args.ToolTipSize = new Size(560, 414);
            };
            _workProfileToolTip.Draw += (sender, args) =>
            {
                args.Graphics.FillRectangle(Brushes.White, args.Bounds);
                using (var pen = new Pen(BorderColor))
                    args.Graphics.DrawRectangle(pen, 0, 0, Math.Max(0, args.Bounds.Width - 1), Math.Max(0, args.Bounds.Height - 1));
                DrawWorkProfileToolTip(args.Graphics, args.Bounds);
            };
            _workProfileToolTip.SetToolTip(_workProfile, text);
            _workProfileToolTip.SetToolTip(frame, text);
        }

        private static void DrawWorkProfileToolTip(Graphics graphics, Rectangle bounds)
        {
            const TextFormatFlags flags = TextFormatFlags.Left | TextFormatFlags.Top |
                TextFormatFlags.NoPrefix | TextFormatFlags.WordBreak;
            using (var titleFont = new Font("맑은 고딕", 10.5F, FontStyle.Bold))
            using (var headingFont = new Font("맑은 고딕", 9.5F, FontStyle.Bold))
            using (var bodyFont = new Font("맑은 고딕", 9.5F, FontStyle.Regular))
            using (var separator = new Pen(BorderColor))
            {
                var content = new Rectangle(bounds.Left + 14, bounds.Top + 12, bounds.Width - 28, bounds.Height - 24);
                TextRenderer.DrawText(graphics, "작업 모드 안내", titleFont,
                    new Rectangle(content.Left + 2, content.Top, content.Width, 24), SidebarColor,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                graphics.DrawLine(separator, content.Left, content.Top + 29, content.Right, content.Top + 29);

                var y = content.Top + 38;
                DrawWorkProfileSection(graphics, content.Left, ref y, content.Width,
                    "속도 우선",
                    "대량의 독립적인 읽기·검색을 한 번에 처리해 GPT↔MCP 왕복 횟수를 줄입니다. 큰 프로젝트 탐색이나 반복 조회가 많은 작업에 유리합니다.",
                    "최대 64개  ·  동시 8개  ·  기본 60,000자  ·  최대 80,000자",
                    false, headingFont, bodyFont, flags);
                DrawWorkProfileSection(graphics, content.Left, ref y, content.Width,
                    "균형",
                    "대부분의 로컬 개발 작업에 권장합니다. 호출 수를 충분히 줄이면서 한 번의 결과가 지나치게 커지지 않도록 조정한 기본 모드입니다.",
                    "최대 32개  ·  동시 4개  ·  기본 48,000자  ·  최대 64,000자",
                    true, headingFont, bodyFont, flags);
                DrawWorkProfileSection(graphics, content.Left, ref y, content.Width,
                    "안정성 우선",
                    "작은 묶음으로 처리해 결과 크기와 로컬 자원 사용 폭을 줄입니다. 대형 파일이나 변동이 많은 작업을 보수적으로 다룰 때 적합합니다.",
                    "최대 10개  ·  동시 1개  ·  기본 20,000자  ·  최대 30,000자",
                    false, headingFont, bodyFont, flags);

                var safeTop = y + 3;
                TextRenderer.DrawText(graphics, "공통 안전장치", headingFont,
                    new Rectangle(content.Left + 2, safeTop, content.Width - 4, 22), TextColor,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
                TextRenderer.DrawText(graphics,
                    "원자적 저장 · 안전한 되돌리기 · AGENTS.md 지침 확인 · 패치 사전 검증은 모든 모드에서 동일하게 유지됩니다.",
                    bodyFont, new Rectangle(content.Left + 2, safeTop + 24, content.Width - 4, 42),
                    Color.FromArgb(89, 97, 105), flags);
            }
        }

        private static void DrawWorkProfileSection(Graphics graphics, int left, ref int y, int width,
            string title, string description, string limits, bool recommended,
            Font headingFont, Font bodyFont, TextFormatFlags flags)
        {
            const int height = 86;
            var box = new Rectangle(left, y, width, height);
            using (var background = new SolidBrush(recommended
                ? Color.FromArgb(239, 247, 252)
                : Color.FromArgb(250, 251, 252)))
            using (var pen = new Pen(recommended ? Color.FromArgb(160, 202, 229) : BorderColor))
            {
                graphics.FillRectangle(background, box);
                graphics.DrawRectangle(pen, box.Left, box.Top, box.Width - 1, box.Height - 1);
            }

            TextRenderer.DrawText(graphics, title, headingFont,
                new Rectangle(box.Left + 10, box.Top + 7, 120, 21),
                recommended ? SidebarSelectedColor : TextColor,
                TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            if (recommended)
            {
                var badge = new Rectangle(box.Left + 71, box.Top + 7, 42, 20);
                using (var badgeBrush = new SolidBrush(SidebarColor)) graphics.FillRectangle(badgeBrush, badge);
                using (var badgeFont = new Font("맑은 고딕", 8F, FontStyle.Bold))
                    TextRenderer.DrawText(graphics, "권장", badgeFont, badge, Color.White,
                        TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            }
            TextRenderer.DrawText(graphics, description, bodyFont,
                new Rectangle(box.Left + 10, box.Top + 31, box.Width - 20, 35), TextColor, flags);
            TextRenderer.DrawText(graphics, limits, bodyFont,
                new Rectangle(box.Left + 10, box.Bottom - 22, box.Width - 20, 18),
                Color.FromArgb(89, 97, 105),
                TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            y += height + 7;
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
            if (state == "running") { _statusText.Text = "실행 중"; _statusDot.ForeColor = Color.FromArgb(22, 163, 74); }
            else if (state == "starting") { _statusText.Text = "시작 중"; _statusDot.ForeColor = Color.FromArgb(217, 119, 6); }
            else if (state == "error") { _statusText.Text = "오류"; _statusDot.ForeColor = Color.FromArgb(220, 38, 38); }
            else { _statusText.Text = "중지됨"; _statusDot.ForeColor = Color.FromArgb(156, 163, 175); }
            if (_trayIcon != null) _trayIcon.Text = "웹쫀쿠 UI · " + _statusText.Text;
        }

        private void SetMessage(string text) { _message.Text = text; }

        private void CopyText(string text, string confirmation)
        {
            if (string.IsNullOrEmpty(text)) return;
            Clipboard.SetText(text);
            SetMessage(confirmation);
        }

        private void UpdateEndpointPreview() { _endpoint.Text = "http://127.0.0.1:" + _config.Port + "/wjk"; }

        private static Label LabelFor(string text)
        {
            return new Label { Text = text, AutoSize = true, Anchor = AnchorStyles.Left, ForeColor = TextColor };
        }

        private static void DrawWorkProfileItem(object sender, DrawItemEventArgs args)
        {
            var combo = sender as ComboBox;
            if (combo == null || args.Index < 0 || args.Index >= combo.Items.Count) return;
            args.DrawBackground();
            var bounds = new Rectangle(args.Bounds.X + 4, args.Bounds.Y, Math.Max(0, args.Bounds.Width - 8), args.Bounds.Height);
            TextRenderer.DrawText(args.Graphics, combo.Items[args.Index].ToString(), combo.Font, bounds,
                args.ForeColor, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix);
            args.DrawFocusRectangle();
        }

        private static Control FlatInputFor(TextBox input)
        {
            input.Dock = DockStyle.Fill;
            input.Margin = new Padding(0);
            var frame = new FlatInputPanel(BorderColor)
            {
                Height = 32,
                Anchor = AnchorStyles.Left | AnchorStyles.Right
            };
            frame.Controls.Add(input);
            return frame;
        }

        private static Control FlatBoxFor(Control content)
        {
            content.Dock = DockStyle.Fill;
            content.Margin = new Padding(0);
            var frame = new FlatInputPanel(BorderColor, new Padding(1))
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0)
            };
            frame.Controls.Add(content);
            return frame;
        }

        private static Button ButtonFor(string text, EventHandler action)
        {
            var width = ButtonWidthFor(text);
            var button = new Button
            {
                Text = text,
                AutoSize = false,
                Size = new Size(width, 32),
                MinimumSize = new Size(width, 32),
                Padding = new Padding(6, 1, 6, 2),
                Margin = new Padding(3, 2, 3, 2),
                Anchor = AnchorStyles.None,
                FlatStyle = FlatStyle.Flat,
                BackColor = WorkAreaColor,
                ForeColor = TextColor,
                Font = new Font("맑은 고딕", 9.5F, FontStyle.Regular),
                Cursor = Cursors.Hand,
                UseVisualStyleBackColor = false
            };
            button.FlatAppearance.BorderColor = BorderColor;
            button.FlatAppearance.BorderSize = 1;
            button.FlatAppearance.MouseOverBackColor = Color.FromArgb(239, 247, 252);
            button.FlatAppearance.MouseDownBackColor = Color.FromArgb(224, 240, 250);
            button.Click += action;
            return button;
        }

        internal static int ButtonWidthFor(string text)
        {
            using (var font = new Font("맑은 고딕", 9.5F, FontStyle.Regular))
                return Math.Max(85, TextRenderer.MeasureText(text ?? "", font).Width + 28);
        }

        private static DataGridView CreateGrid(string[] headings, int[] widths)
        {
            var grid = new DataGridView
            {
                Dock = DockStyle.Fill,
                ReadOnly = true,
                AllowUserToAddRows = false,
                AllowUserToDeleteRows = false,
                AllowUserToOrderColumns = false,
                RowHeadersVisible = false,
                SelectionMode = DataGridViewSelectionMode.FullRowSelect,
                MultiSelect = false,
                AutoSizeRowsMode = DataGridViewAutoSizeRowsMode.None,
                AutoGenerateColumns = false,
                BackgroundColor = SystemColors.Window,
                BorderStyle = BorderStyle.None,
                GridColor = Color.FromArgb(225, 230, 235),
                EnableHeadersVisualStyles = false,
                ColumnHeadersBorderStyle = DataGridViewHeaderBorderStyle.None,
                CellBorderStyle = DataGridViewCellBorderStyle.SingleHorizontal,
                ColumnHeadersHeight = 32,
                ColumnHeadersHeightSizeMode = DataGridViewColumnHeadersHeightSizeMode.DisableResizing,
                RowTemplate = { Height = 29 }
            };
            grid.ColumnHeadersDefaultCellStyle.BackColor = HeaderColor;
            grid.ColumnHeadersDefaultCellStyle.ForeColor = TextColor;
            grid.ColumnHeadersDefaultCellStyle.Font = new Font("맑은 고딕", 9.5F, FontStyle.Regular);
            grid.ColumnHeadersDefaultCellStyle.SelectionBackColor = HeaderColor;
            grid.ColumnHeadersDefaultCellStyle.Alignment = DataGridViewContentAlignment.MiddleLeft;
            grid.ColumnHeadersDefaultCellStyle.Padding = new Padding(5, 0, 5, 0);
            grid.ColumnHeadersDefaultCellStyle.WrapMode = DataGridViewTriState.False;
            grid.DefaultCellStyle.BackColor = Color.White;
            grid.DefaultCellStyle.ForeColor = TextColor;
            grid.DefaultCellStyle.SelectionBackColor = Color.FromArgb(218, 237, 249);
            grid.DefaultCellStyle.SelectionForeColor = TextColor;
            grid.DefaultCellStyle.Padding = new Padding(3, 0, 3, 0);
            grid.CellPainting += PaintGridHeader;
            for (var index = 0; index < headings.Length; index++)
                grid.Columns.Add(new DataGridViewTextBoxColumn { HeaderText = headings[index], Width = widths[index], SortMode = DataGridViewColumnSortMode.NotSortable });
            return grid;
        }

        private static DataGridView CreatePathRuleGrid()
        {
            var grid = CreateGrid(new[] { "디렉터리", "읽기", "쓰기" }, new[] { 650, 90, 90 });
            grid.ReadOnly = false;
            grid.Columns.Clear();
            grid.Columns.Add(new DataGridViewTextBoxColumn
            {
                HeaderText = "디렉터리", AutoSizeMode = DataGridViewAutoSizeColumnMode.Fill,
                ReadOnly = true, SortMode = DataGridViewColumnSortMode.NotSortable
            });
            grid.Columns.Add(new DataGridViewCheckBoxColumn
            {
                HeaderText = "읽기", Width = 90, ReadOnly = false,
                SortMode = DataGridViewColumnSortMode.NotSortable,
                FlatStyle = FlatStyle.Standard
            });
            grid.Columns.Add(new DataGridViewCheckBoxColumn
            {
                HeaderText = "쓰기", Width = 90, ReadOnly = false,
                SortMode = DataGridViewColumnSortMode.NotSortable,
                FlatStyle = FlatStyle.Standard
            });
            grid.CurrentCellDirtyStateChanged += (sender, args) =>
            {
                if (grid.IsCurrentCellDirty) grid.CommitEdit(DataGridViewDataErrorContexts.Commit);
            };
            return grid;
        }

        private static void PaintGridHeader(object sender, DataGridViewCellPaintingEventArgs args)
        {
            if (args.RowIndex != -1 || args.ColumnIndex < 0) return;
            args.PaintBackground(args.CellBounds, false);
            args.PaintContent(args.CellBounds);
            using (var pen = new Pen(BorderColor))
            {
                var right = args.CellBounds.Right - 1;
                var bottom = args.CellBounds.Bottom - 1;
                args.Graphics.DrawLine(pen, args.CellBounds.Left, bottom, right, bottom);
                var grid = sender as DataGridView;
                if (grid != null && args.ColumnIndex < grid.ColumnCount - 1)
                    args.Graphics.DrawLine(pen, right, args.CellBounds.Top, right, bottom);
            }
            args.Handled = true;
        }

        // Preserve actual stable identities without changing columns or ordering.
        internal static void ReplaceStableRows(DataGridView grid, IEnumerable<KeyValuePair<string, object[]>> rows)
        {
            if (grid.IsDisposed || grid.Disposing) return;
            var desired = rows.ToArray();
            int oldCount = grid.Rows.Count, common = Math.Min(oldCount, desired.Length);
            var oldKeys = new HashSet<string>(StringComparer.Ordinal);
            var newKeys = new HashSet<string>(StringComparer.Ordinal);
            bool stable = grid.DataSource == null && grid.SortedColumn == null &&
                !grid.AllowUserToAddRows && !grid.IsCurrentCellInEditMode && !grid.IsCurrentCellDirty;
            for (int i = 0; stable && i < oldCount; i++)
            {
                var key = grid.Rows[i].Tag as string;
                stable = !string.IsNullOrEmpty(key) && oldKeys.Add(key);
            }
            for (int i = 0; stable && i < desired.Length; i++)
            {
                var row = desired[i];
                stable = !string.IsNullOrEmpty(row.Key) && newKeys.Add(row.Key) &&
                    row.Value != null && row.Value.Length == grid.ColumnCount &&
                    (i >= common || string.Equals(grid.Rows[i].Tag as string, row.Key, StringComparison.Ordinal));
            }
            grid.SuspendLayout();
            try
            {
                if (!stable)
                {
                    grid.Rows.Clear();
                    foreach (var row in desired)
                    {
                        var index = grid.Rows.Add(row.Value);
                        grid.Rows[index].Tag = row.Key;
                    }
                    return;
                }
                for (var i = 0; i < common; i++)
                    for (var j = 0; j < desired[i].Value.Length; j++)
                        if (!object.Equals(grid.Rows[i].Cells[j].Value, desired[i].Value[j]))
                            grid.Rows[i].Cells[j].Value = desired[i].Value[j];
                for (var i = oldCount - 1; i >= desired.Length; i--) grid.Rows.RemoveAt(i);
                for (var i = oldCount; i < desired.Length; i++)
                {
                    var index = grid.Rows.Add(desired[i].Value);
                    grid.Rows[index].Tag = desired[i].Key;
                }
            }
            finally { grid.ResumeLayout(); }
        }

        private static void ReplaceRows(DataGridView grid, IEnumerable<object[]> rows)
        {
            grid.SuspendLayout();
            try
            {
                grid.Rows.Clear();
                foreach (var row in rows) grid.Rows.Add(row);
            }
            finally { grid.ResumeLayout(); }
        }

        private static long UnixNow() { return (long)(DateTime.UtcNow - new DateTime(1970, 1, 1)).TotalSeconds; }

        private static string FormatTime(long value)
        {
            if (value <= 0) return "-";
            return new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc).AddSeconds(value).ToLocalTime().ToString("yyyy-MM-dd HH:mm:ss");
        }

        private static string Tail(string value, int count)
        {
            if (string.IsNullOrEmpty(value)) return "-";
            return "…" + (value.Length <= count ? value : value.Substring(value.Length - count));
        }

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

    internal sealed class FlatInputPanel : Panel
    {
        private readonly Color _borderColor;

        internal FlatInputPanel(Color borderColor)
            : this(borderColor, new Padding(7, 6, 7, 5))
        {
        }

        internal FlatInputPanel(Color borderColor, Padding padding)
        {
            _borderColor = borderColor;
            BackColor = Color.White;
            Padding = padding;
            SetStyle(ControlStyles.UserPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
        }

        protected override void OnPaint(PaintEventArgs args)
        {
            base.OnPaint(args);
            using (var pen = new Pen(_borderColor))
                args.Graphics.DrawRectangle(pen, 0, 0, Math.Max(0, Width - 1), Math.Max(0, Height - 1));
        }

        protected override void OnEnabledChanged(EventArgs args)
        {
            BackColor = Enabled ? Color.White : SystemColors.Control;
            base.OnEnabledChanged(args);
            Invalidate();
        }
    }

    internal static class NativeMethods
    {
        internal const int WmNcHitTest = 0x0084;
        internal const int WmNcLeftButtonDown = 0x00A1;
        internal const int HtClient = 1;
        internal const int HtCaption = 2;
        internal const int HtLeft = 10;
        internal const int HtRight = 11;
        internal const int HtTop = 12;
        internal const int HtTopLeft = 13;
        internal const int HtTopRight = 14;
        internal const int HtBottom = 15;
        internal const int HtBottomLeft = 16;
        internal const int HtBottomRight = 17;
        private const int DwmWindowCornerPreference = 33;
        private const int DwmRound = 2;

        [DllImport("user32.dll")]
        [return: MarshalAs(UnmanagedType.Bool)]
        internal static extern bool ReleaseCapture();

        [DllImport("user32.dll")]
        internal static extern IntPtr SendMessage(IntPtr handle, int message, IntPtr wordParameter, IntPtr longParameter);

        [DllImport("dwmapi.dll")]
        private static extern int DwmSetWindowAttribute(IntPtr handle, int attribute, ref int value, int valueSize);

        internal static void EnableRoundedCorners(IntPtr handle)
        {
            if (Environment.OSVersion.Version.Major < 10) return;
            try
            {
                var preference = DwmRound;
                DwmSetWindowAttribute(handle, DwmWindowCornerPreference, ref preference, sizeof(int));
            }
            catch (DllNotFoundException) { }
            catch (EntryPointNotFoundException) { }
        }
    }

    internal static class TrayWindowPolicy
    {
        internal static bool ShouldHide(CloseReason reason, bool exitRequested)
        {
            return !exitRequested && reason == CloseReason.UserClosing;
        }
    }
}
