using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Linq;
using System.Threading.Tasks;
using System.Windows.Forms;
using System.Globalization;

namespace WebJku
{
    internal sealed partial class MainForm
    {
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
            window.RowStyles.Add(new RowStyle(SizeType.Absolute, 40));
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
                Padding = new Padding(18, 14, 18, 8),
                Margin = new Padding(0),
                ColumnCount = 1,
                RowCount = 5,
                BackColor = WorkAreaColor
            };
            _rootLayout = root;
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 55));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 180));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 78));
            root.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 28));
            shell.Controls.Add(root, 1, 0);

            _pageTitle.Text = MainTabTitles()[0];
            _pageTitle.Dock = DockStyle.Fill;
            _pageTitle.Margin = new Padding(0);
            _pageTitle.ForeColor = TextColor;
            _pageTitle.Font = new Font("Segoe UI", 15.75F, FontStyle.Bold);
            _pageTitle.TextAlign = ContentAlignment.MiddleLeft;
            _pageDescription.Dock = DockStyle.Fill;
            _pageDescription.Margin = new Padding(0);
            _pageDescription.ForeColor = DashboardTheme.Muted;
            _pageDescription.AutoEllipsis = true;
            _pageDescription.TextAlign = ContentAlignment.MiddleLeft;
            var heading = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 2,
                Margin = new Padding(0, 0, 4, 4), BackColor = WorkAreaColor };
            heading.RowStyles.Add(new RowStyle(SizeType.Absolute, 30));
            heading.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            heading.Controls.Add(_pageTitle, 0, 0);
            heading.Controls.Add(_pageDescription, 0, 1);
            var contentHeader = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 2, RowCount = 1, Margin = new Padding(0), BackColor = WorkAreaColor };
            contentHeader.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            contentHeader.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            contentHeader.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            _summary.AutoSize = true;
            _summary.Anchor = AnchorStyles.Right;
            _summary.Margin = new Padding(6, 0, 0, 6);
            _summary.ForeColor = DashboardTheme.Muted;
            contentHeader.Controls.Add(heading, 0, 0);
            contentHeader.Controls.Add(_summary, 1, 0);
            root.Controls.Add(contentHeader, 0, 0);

            var serverCard = new RoundedSurface { Name = "serverConnectionCard", Dock = DockStyle.Fill,
                Margin = new Padding(0, 0, 0, 10), Padding = new Padding(12, 8, 12, 8) };
            _serverCard = serverCard;
            var serverLayout = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 1, RowCount = 4,
                Margin = new Padding(0), BackColor = DashboardTheme.Surface };
            serverLayout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            serverLayout.RowStyles.Add(new RowStyle(SizeType.Absolute, 28));
            for (int i = 0; i < 3; i++) serverLayout.RowStyles.Add(new RowStyle(SizeType.Percent, 100f / 3));
            serverLayout.Controls.Add(CardTitle("서버 연결"), 0, 0);
            serverCard.Controls.Add(serverLayout);
            root.Controls.Add(serverCard, 0, 1);

            var endpointRow = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 3, RowCount = 1, BackColor = DashboardTheme.Surface };
            _endpointRow = endpointRow;
            endpointRow.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            endpointRow.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 82));
            endpointRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            endpointRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            endpointRow.Controls.Add(LabelFor("로컬 주소"), 0, 0);
            _endpoint.ReadOnly = true;
            _endpoint.BackColor = DashboardTheme.Field;
            _endpoint.BorderStyle = BorderStyle.None;
            _endpoint.Font = new Font("Segoe UI", 9.5F, FontStyle.Regular);
            _endpoint.AutoSize = false;
            var endpointInput = FlatInputFor(_endpoint);
            endpointInput.Margin = new Padding(8, 0, 8, 0);
            endpointRow.Controls.Add(endpointInput, 1, 0);
            var copyEndpoint = ButtonFor("복사", (sender, args) => CopyText(_endpoint.Text, "로컬 주소를 복사했습니다"));
            endpointRow.Controls.Add(copyEndpoint, 2, 0);
            serverLayout.Controls.Add(endpointRow, 0, 1);

            var oauth = new Panel { Dock = DockStyle.Fill, BorderStyle = BorderStyle.None, Padding = new Padding(0), BackColor = DashboardTheme.Surface };
            _oauthPanel = oauth;
            var oauthRow = new TableLayoutPanel { Dock = DockStyle.Fill, ColumnCount = 5, RowCount = 1, Margin = new Padding(0), BackColor = DashboardTheme.Surface };
            oauthRow.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 82));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            oauthRow.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            oauthRow.Controls.Add(LabelFor("OAuth 암호"), 0, 0);
            _ownerToken.Dock = DockStyle.Fill;
            _ownerToken.ReadOnly = true;
            _ownerToken.BackColor = DashboardTheme.Field;
            _ownerToken.BorderStyle = BorderStyle.None;
            _ownerToken.Font = new Font("Segoe UI", 9.5F, FontStyle.Regular);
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
            serverLayout.Controls.Add(oauth, 0, 2);

            var buttons = new FlowLayoutPanel { Dock = DockStyle.Fill, FlowDirection = FlowDirection.LeftToRight, WrapContents = false, Margin = new Padding(0), BackColor = DashboardTheme.Surface };
            buttons.Controls.Add(ButtonFor("시작", async (sender, args) => await StartServerAsync(), true));
            buttons.Controls.Add(ButtonFor("중지", async (sender, args) => await StopServerAsync()));
            buttons.Controls.Add(ButtonFor("재시작", async (sender, args) => await RestartServerAsync()));
            _workProfile.DropDownStyle = ComboBoxStyle.DropDownList;
            _workProfile.Dock = DockStyle.Fill;
            _workProfile.FlatStyle = FlatStyle.Flat;
            _workProfile.BackColor = DashboardTheme.Field;
            _workProfile.ForeColor = TextColor;
            _workProfile.Font = new Font("Segoe UI", 9.5F, FontStyle.Regular);
            _workProfile.DrawMode = DrawMode.OwnerDrawFixed;
            _workProfile.ItemHeight = 24;
            _workProfile.Margin = new Padding(0);
            _workProfile.DrawItem += DrawWorkProfileItem;
            _workProfile.Items.AddRange(new object[] { "속도 우선", "균형", "안정성 우선" });
            _workProfile.SelectedIndexChanged += (sender, args) => ChangeWorkProfile();
            var workProfileFrame = new FlatInputPanel(BorderColor, new Padding(4, 2, 4, 2))
            {
                Size = new Size(108, 32),
                MinimumSize = new Size(108, 32),
                Margin = new Padding(3, 2, 3, 2)
            };
            workProfileFrame.Controls.Add(_workProfile);
            ConfigureWorkProfileToolTip(workProfileFrame);
            buttons.Controls.Add(workProfileFrame);
            _autostart.Text = "윈도우 시작 시 서버 자동 실행";
            _autostart.AutoSize = true;
            _autostart.BackColor = DashboardTheme.Surface;
            _autostart.ForeColor = TextColor;
            _autostart.Margin = new Padding(6, 7, 0, 0);
            _autostart.CheckedChanged += (sender, args) => ToggleAutostart();
            buttons.Controls.Add(_autostart);
            var controls = BuildServerCommandRow(buttons, async (sender, args) => await CheckForUpdateAsync(true), out _updateButton);
            _serverControls = controls;
            serverLayout.Controls.Add(controls, 0, 3);

            _metricStrip = BuildMetrics();
            root.Controls.Add(_metricStrip, 0, 2);

            for (var index = 0; index < _pages.Length; index++)
                _pages[index] = new RoundedSurface { Name = "dashboardPage" + index, Dock = DockStyle.Fill, Padding = new Padding(12, 8, 12, 10), BackColor = DashboardTheme.Surface };
            BuildSessionTab(_pages[SessionPageIndex]);
            BuildConnectionTab(_pages[ConnectionPageIndex]);
            BuildDiagnosticTab(_pages[DiagnosticPageIndex]);
            BuildPathPolicyTab(_pages[PathPolicyPageIndex]);
            BuildExtensionsTab(_pages[ExtensionsPageIndex]);
            BuildAuthorityTab(_pages[AuthorityPageIndex]);
            _pageHost.Dock = DockStyle.Fill;
            _pageHost.Margin = new Padding(0);
            _pageHost.BackColor = WorkAreaColor;
            foreach (var page in _pages) _pageHost.Controls.Add(page);
            root.Controls.Add(_pageHost, 0, 3);

            _message.Text = "준비됨";
            _message.AutoEllipsis = true;
            _message.Dock = DockStyle.Fill;
            _message.TextAlign = ContentAlignment.MiddleLeft;
            _message.ForeColor = DashboardTheme.Muted;
            _message.BackColor = WorkAreaColor;
            root.Controls.Add(_message, 0, 4);
            UpdateDashboard(null);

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
                BackColor = DashboardTheme.Surface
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
                        int width = Math.Max(68, TextRenderer.MeasureText(button.Text, button.Font).Width + 18);
                        button.MinimumSize = new Size(width, 32);
                        button.Size = new Size(width, 32);
                    }
                }
            update = ButtonFor("업데이트", action, true);
            update.Name = "updateButton";
            update.AccessibleName = "업데이트 확인";
            controls.Controls.Add(buttons, 0, 0);
            controls.Controls.Add(update, 1, 0);
            return controls;
        }

        // Read the loaded assembly, not a potentially replaced on-disk image.
        internal static string RunningVersionTitle()
        {
            return "🍪  v" + typeof(MainForm).Assembly.GetName().Version.ToString(3);
        }

        private Control BuildTitleBar()
        {
            var titleBar = new Panel
            {
                Dock = DockStyle.Fill, Margin = new Padding(0),
                BackColor = DashboardTheme.Header,
                Font = new Font("Segoe UI", 9.5F, FontStyle.Bold)
            };
            var controls = new FlowLayoutPanel
            {
                Dock = DockStyle.Right, Width = 126, Margin = new Padding(0),
                FlowDirection = FlowDirection.RightToLeft, WrapContents = false,
                BackColor = DashboardTheme.Header
            };
            var close = CaptionButton("\uE8BB", true, (sender, args) => Close());
            close.AccessibleName = "닫기";
            var maximize = CaptionButton("\uE922", false, (sender, args) => ToggleMaximize());
            maximize.AccessibleName = "최대화 또는 복원";
            var minimize = CaptionButton("\uE921", false, (sender, args) => WindowState = FormWindowState.Minimized);
            minimize.AccessibleName = "최소화";
            controls.Controls.Add(close);
            controls.Controls.Add(maximize);
            controls.Controls.Add(minimize);
            titleBar.Controls.Add(controls);
            Resize += (sender, args) =>
            {
                maximize.Text = WindowState == FormWindowState.Maximized ? "\uE923" : "\uE922";
            };
            titleBar.Paint += (sender, args) =>
            {
                using (var brush = new SolidBrush(DashboardTheme.HeaderBrand))
                    args.Graphics.FillRectangle(brush, 0, 0, 190, titleBar.Height);
                if (Icon != null) args.Graphics.DrawIcon(Icon, new Rectangle(18, (titleBar.Height - 18) / 2, 18, 18));
                var titleBounds = new Rectangle(46, 0, Math.Max(0, titleBar.ClientSize.Width - 50 - controls.Width), titleBar.ClientSize.Height - 1);
                TextRenderer.DrawText(args.Graphics, "웹쫀쿠 v" + typeof(MainForm).Assembly.GetName().Version.ToString(3), titleBar.Font, titleBounds, DashboardTheme.Ink,
                    TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.NoPrefix | TextFormatFlags.EndEllipsis);
                using (var pen = new Pen(DashboardTheme.HeaderBrand))
                    args.Graphics.DrawLine(pen, 0, titleBar.Height - 1, titleBar.Width, titleBar.Height - 1);
            };
            titleBar.MouseDown += DragWindow;
            titleBar.DoubleClick += (sender, args) => ToggleMaximize();
            return titleBar;
        }

        private static Button CaptionButton(string glyph, bool closeButton, EventHandler action)
        {
            var button = new Button
            {
                Text = glyph,
                Size = new Size(42, 40),
                Margin = new Padding(0),
                Padding = new Padding(0),
                FlatStyle = FlatStyle.Flat,
                BackColor = DashboardTheme.Header,
                ForeColor = DashboardTheme.Ink,
                Font = new Font("Segoe MDL2 Assets", 9F, FontStyle.Regular),
                TextAlign = ContentAlignment.MiddleCenter,
                UseVisualStyleBackColor = false,
                TabStop = false
            };
            button.FlatAppearance.BorderSize = 0;
            button.FlatAppearance.MouseOverBackColor = closeButton
                ? Color.FromArgb(232, 17, 35)
                : DashboardTheme.HeaderBrand;
            button.FlatAppearance.MouseDownBackColor = closeButton
                ? Color.FromArgb(200, 12, 28)
                : DashboardTheme.Tint;
            if (closeButton)
            {
                button.MouseEnter += (sender, args) => button.ForeColor = Color.White;
                button.MouseLeave += (sender, args) => button.ForeColor = DashboardTheme.Ink;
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

            const int radius = 3;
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
            var sidebar = new Panel { Dock = DockStyle.Fill, BackColor = SidebarColor, Margin = new Padding(0), Padding = new Padding(0, 0, 1, 0) };
            sidebar.Paint += (sender, args) =>
            {
                using (var pen = new Pen(DashboardTheme.SidebarLine))
                    args.Graphics.DrawLine(pen, sidebar.Width - 1, 0, sidebar.Width - 1, sidebar.Height);
            };
            var layout = new TableLayoutPanel
            {
                Dock = DockStyle.Fill, BackColor = SidebarColor,
                Margin = new Padding(0), Padding = new Padding(10, 0, 10, 10),
                ColumnCount = 1, RowCount = 4
            };
            layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 76));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 26));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 84));
            sidebar.Controls.Add(layout);

            var brand = new TableLayoutPanel
            {
                Dock = DockStyle.Fill, Margin = new Padding(0),
                Padding = new Padding(8, 10, 2, 10),
                ColumnCount = 2, RowCount = 1, BackColor = SidebarColor
            };
            brand.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 35));
            brand.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            brand.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            var cookieIcon = new PictureBox
            {
                Size = new Size(32, 32), Anchor = AnchorStyles.Left,
                Margin = new Padding(0), BackColor = SidebarColor,
                SizeMode = PictureBoxSizeMode.Zoom, Image = Icon == null ? null : Icon.ToBitmap()
            };
            cookieIcon.Disposed += (sender, args) => { if (cookieIcon.Image != null) cookieIcon.Image.Dispose(); };
            var brandLabels = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(5, 8, 0, 6),
                RowCount = 2, ColumnCount = 1, BackColor = SidebarColor };
            brandLabels.RowStyles.Add(new RowStyle(SizeType.Absolute, 27));
            brandLabels.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            var brandText = new Label { Text = "웹쫀쿠", Dock = DockStyle.Fill, Margin = new Padding(0),
                ForeColor = DashboardTheme.SidebarInk, Font = new Font("Segoe UI Semibold", 14.25F, FontStyle.Regular), TextAlign = ContentAlignment.MiddleLeft };
            var brandCaption = new Label { Text = "로컬 MCP 관리", Dock = DockStyle.Fill, Margin = new Padding(0),
                ForeColor = DashboardTheme.SidebarMuted, Font = new Font("Segoe UI", 8F), TextAlign = ContentAlignment.TopLeft };
            brandLabels.Controls.Add(brandText, 0, 0);
            brandLabels.Controls.Add(brandCaption, 0, 1);
            brand.Controls.Add(cookieIcon, 0, 0);
            brand.Controls.Add(brandLabels, 1, 0);
            brand.MouseDown += DragWindow;
            cookieIcon.MouseDown += DragWindow;
            brandText.MouseDown += DragWindow;
            layout.Controls.Add(brand, 0, 0);
            layout.Controls.Add(new Label { Text = "작업 공간", Dock = DockStyle.Fill, Margin = new Padding(10, 0, 0, 0),
                ForeColor = DashboardTheme.SidebarMuted, Font = new Font("Segoe UI", 8F, FontStyle.Bold),
                TextAlign = ContentAlignment.MiddleLeft }, 0, 1);

            var menu = new TableLayoutPanel { Dock = DockStyle.Fill, RowCount = MainTabTitles().Length + 1, ColumnCount = 1,
                Margin = new Padding(0), BackColor = SidebarColor };
            menu.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            var titles = MainTabTitles();
            for (var index = 0; index < titles.Length; index++)
            {
                var pageIndex = index;
                menu.RowStyles.Add(new RowStyle(SizeType.Absolute, 46));
                var button = new DashboardButton
                {
                    Text = titles[index], AccessibleName = titles[index], NavigationIcon = index == AuthorityPageIndex ? 4 : index == ExtensionsPageIndex ? 5 : index,
                    Dock = DockStyle.Fill, Margin = new Padding(0, 0, 0, 2),
                    BackColor = DashboardTheme.Sidebar, ForeColor = DashboardTheme.SidebarInk,
                    Font = new Font("Segoe UI", 9.75F, FontStyle.Regular), Cursor = Cursors.Hand
                };
                button.Click += (sender, args) => SelectPage(pageIndex);
                _navigationButtons.Add(button);
                menu.Controls.Add(button, 0, index);
            }
            menu.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.Controls.Add(menu, 0, 2);

            var statusCard = new RoundedSurface { Dock = DockStyle.Fill, Margin = new Padding(0, 5, 0, 0),
                BackColor = DashboardTheme.Canvas, Padding = new Padding(8, 9, 8, 8), CornerRadius = 4, StrokeColor = DashboardTheme.SidebarLine };
            var status = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(0),
                ColumnCount = 2, RowCount = 2, BackColor = DashboardTheme.SidebarActive };
            status.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 23));
            status.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            status.RowStyles.Add(new RowStyle(SizeType.Absolute, 22));
            status.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            var caption = new Label { Text = "서버 상태", Dock = DockStyle.Fill, Margin = new Padding(4, 0, 0, 0),
                ForeColor = DashboardTheme.SidebarMuted, Font = new Font("Segoe UI", 8.5F),
                TextAlign = ContentAlignment.MiddleLeft };
            status.Controls.Add(caption, 0, 0);
            status.SetColumnSpan(caption, 2);
            _statusDot.Text = "●";
            _statusDot.AutoSize = false;
            _statusDot.ForeColor = DashboardTheme.SidebarMuted;
            _statusDot.Font = new Font("Segoe UI Symbol", 11F, FontStyle.Bold);
            _statusDot.Dock = DockStyle.Fill;
            _statusDot.Margin = new Padding(0);
            _statusDot.TextAlign = ContentAlignment.MiddleCenter;
            _statusText.Text = "중지됨";
            _statusText.Dock = DockStyle.Fill;
            _statusText.Margin = new Padding(2, 0, 0, 0);
            _statusText.ForeColor = DashboardTheme.SidebarInk;
            _statusText.Font = new Font("Segoe UI", 10F, FontStyle.Bold);
            _statusText.TextAlign = ContentAlignment.MiddleLeft;
            status.Controls.Add(_statusDot, 0, 1);
            status.Controls.Add(_statusText, 1, 1);
            statusCard.Controls.Add(status);
            layout.Controls.Add(statusCard, 0, 3);
            return sidebar;
        }

        private static Label CardTitle(string title)
        {
            var label = new Label { Text = title, Dock = DockStyle.Fill, Margin = new Padding(2, 0, 0, 0),
                Font = new Font("Segoe UI", 10F, FontStyle.Bold), ForeColor = TextColor,
                TextAlign = ContentAlignment.MiddleLeft, AutoEllipsis = true };
            return label;
        }

        private Control BuildMetrics()
        {
            var strip = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(0, 0, 0, 10),
                ColumnCount = 3, RowCount = 1, BackColor = WorkAreaColor };
            strip.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            var captions = new[] { "활성 채팅", "누적 오류", "누적 경고" };
            for (int i = 0; i < captions.Length; i++)
            {
                strip.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100f / 3));
                var card = new RoundedSurface { Dock = DockStyle.Fill, Margin = new Padding(i == 0 ? 0 : 5, 0, i == 2 ? 0 : 5, 0),
                    Padding = new Padding(24, 6, 12, 6), CornerRadius = 4 };
                int metric = i;
                card.Paint += (sender, args) =>
                {
                    Color line = metric == 1 ? DashboardTheme.Red :
                        metric == 2 ? DashboardTheme.Amber : DashboardTheme.Accent;
                    using (var brush = new SolidBrush(line))
                        DashboardTheme.PaintRounded(args.Graphics, new Rectangle(12, 11, 4, Math.Max(0, card.Height - 22)), 2, line, Color.Empty);
                };
                var content = new TableLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(0), ColumnCount = 1,
                    RowCount = 2, BackColor = DashboardTheme.Surface };
                content.RowStyles.Add(new RowStyle(SizeType.Absolute, 20));
                content.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
                content.Controls.Add(new Label { Text = captions[i], Dock = DockStyle.Fill, Margin = new Padding(0),
                    ForeColor = DashboardTheme.Muted, Font = new Font("Segoe UI", 8.5F),
                    TextAlign = ContentAlignment.MiddleLeft }, 0, 0);
                var value = _metricValues[i];
                value.Name = "metricValue" + i;
                value.AccessibleName = captions[i];
                value.Dock = DockStyle.Fill;
                value.Margin = new Padding(0);
                value.Font = new Font("Segoe UI Semibold", 16.5F, FontStyle.Regular);
                value.ForeColor = TextColor;
                value.TextAlign = ContentAlignment.MiddleLeft;
                content.Controls.Add(value, 0, 1);
                card.Controls.Add(content);
                strip.Controls.Add(card, i, 0);
            }
            return strip;
        }

        private void UpdateDashboard(System.Collections.Generic.Dictionary<string, object> state)
        {
            _summary.Text = state == null ? "서버 연결 없음" : "작업 모드 · " + WorkProfileLabel(Json.Text(state, "work_profile", "balanced"));
            _summary.AccessibleDescription = state == null ? _summary.Text : StateSummary(state);
            var keys = new[] { "active_chat_sessions", "diagnostic_errors", "diagnostic_warnings" };
            for (int i = 0; i < keys.Length; i++)
            {
                long count = state == null ? 0 : Json.Number(state, keys[i]);
                string value = state == null ? "—" : count.ToString("N0", CultureInfo.CurrentCulture);
                if (_metricValues[i].Text != value) _metricValues[i].Text = value;
                _metricValues[i].ForeColor = state == null ? DashboardTheme.Muted :
                    i == 1 && count > 0 ? DashboardTheme.Red :
                    i == 2 && count > 0 ? DashboardTheme.Amber : TextColor;
            }
        }

        private void SelectPage(int index)
        {
            if (index < 0 || index >= _pages.Length || _pages[index] == null) return;
            _selectedPageIndex = index;
            _pageTitle.Text = MainTabTitles()[index];
            _pageDescription.Text = new[] {
                "채팅 연결 상태와 도구 호출 활동을 확인합니다.",
                "클라이언트별 접속 활동을 확인합니다.",
                "오류와 경고를 점검하고 기록을 관리합니다.",
                "경로별 읽기 및 쓰기 권한을 설정합니다.",
                "도구 모드와 Windows·브라우저 제어를 설정하고 부가 기능의 실행 상태를 확인합니다.",
                "MCP 클라이언트에 전달되는 기본 지침입니다."
            }[index];
            UpdateServerMenuVisibility(PageShowsServerMenu(index));
            for (var pageIndex = 0; pageIndex < _pages.Length; pageIndex++)
            {
                _pages[pageIndex].Visible = pageIndex == index;
                if (pageIndex < _navigationButtons.Count)
                    ((DashboardButton)_navigationButtons[pageIndex]).Selected = pageIndex == index;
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
            _serverCard.Visible = visible;
            _metricStrip.Visible = visible;
            _rootLayout.RowStyles[1].Height = visible ? 180 : 0;
            _rootLayout.RowStyles[2].Height = visible ? 78 : 0;
            _summary.Visible = visible;
        }

        private void BuildDiagnosticTab(Control tab)
        {
            var layout = PageLayout(3);
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 30));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
            layout.Controls.Add(CardTitle("진단 기록"), 0, 0);
            layout.Controls.Add(FlatBoxFor(_diagnostics), 0, 1);
            var buttons = PageActions();
            buttons.Controls.Add(ButtonFor("점검", async (sender, args) => await RunDiagnosticsAsync(), true));
            buttons.Controls.Add(ButtonFor("CSV 저장", (sender, args) => SaveDiagnosticReport()));
            buttons.Controls.Add(ButtonFor("복사", (sender, args) => CopySelectedDiagnostic()));
            buttons.Controls.Add(ButtonFor("지우기", async (sender, args) => await ClearDiagnosticsAsync()));
            layout.Controls.Add(buttons, 0, 2);
            tab.Controls.Add(layout);
        }

        private static TableLayoutPanel PageLayout(int rows)
        {
            var layout = new TableLayoutPanel { Dock = DockStyle.Fill, RowCount = rows, ColumnCount = 1,
                Margin = new Padding(0), BackColor = DashboardTheme.Surface };
            layout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            return layout;
        }

        private static FlowLayoutPanel PageActions()
        {
            return new FlowLayoutPanel { Dock = DockStyle.Fill, Margin = new Padding(0, 6, 0, 0),
                WrapContents = false, BackColor = DashboardTheme.Surface };
        }

        private static void BuildGridPage(Control tab, string title, DataGridView grid)
        {
            var layout = PageLayout(2);
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 30));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.Controls.Add(CardTitle(title), 0, 0);
            layout.Controls.Add(FlatBoxFor(grid), 0, 1);
            tab.Controls.Add(layout);
        }

        private void BuildSessionTab(Control tab) { BuildGridPage(tab, "세션 목록", _sessions); }
        private void BuildConnectionTab(Control tab) { BuildGridPage(tab, "접속 목록", _connections); }

        private void BuildPathPolicyTab(Control tab)
        {
            var layout = PageLayout(4);
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 30));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 58));
            layout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            layout.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
            layout.Controls.Add(CardTitle("경로 권한"), 0, 0);
            var help = new Label
            {
                Dock = DockStyle.Fill, Margin = new Padding(6, 4, 6, 4),
                Text = "목록 밖의 경로는 항상 허용합니다. 새 항목은 읽기·쓰기가 모두 허용되며, 추가한 경로와 그 하위에서 제한할 권한의 체크를 끕니다. 둘 다 끄면 완전히 차단하고, 중첩 경로는 가장 구체적인 규칙이 우선합니다.",
                ForeColor = DashboardTheme.Muted, BackColor = DashboardTheme.Surface,
                TextAlign = ContentAlignment.MiddleLeft, AutoEllipsis = true
            };
            layout.Controls.Add(help, 0, 1);
            layout.Controls.Add(FlatBoxFor(_pathRules), 0, 2);
            var buttons = PageActions();
            buttons.Controls.Add(ButtonFor("폴더 추가", (sender, args) => AddPathRule()));
            buttons.Controls.Add(ButtonFor("선택 삭제", (sender, args) => RemovePathRule()));
            buttons.Controls.Add(ButtonFor("저장 및 서버 재시작", async (sender, args) => await SavePathRulesAsync(), true));
            layout.Controls.Add(buttons, 0, 3);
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
            var layout = PageLayout(2);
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
            _authority.BackColor = DashboardTheme.Surface;
            _authority.ForeColor = TextColor;
            _authority.BorderStyle = BorderStyle.None;
            _authority.Font = new Font("Segoe UI", 10F);
            var authorityFrame = new FlatInputPanel(BorderColor, new Padding(9))
            {
                Dock = DockStyle.Fill,
                Margin = new Padding(0)
            };
            authorityFrame.Controls.Add(_authority);
            layout.Controls.Add(authorityFrame, 0, 1);
            tab.Controls.Add(layout);
        }
    }
}
