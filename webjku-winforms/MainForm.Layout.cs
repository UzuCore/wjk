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

        // Read the loaded assembly, not a potentially replaced on-disk image.
        internal static string RunningVersionTitle()
        {
            return "🍪  v" + typeof(MainForm).Assembly.GetName().Version.ToString(3);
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
                TextRenderer.DrawText(args.Graphics, Text, titleBar.Font, titleBounds, TextColor,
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
    }
}
