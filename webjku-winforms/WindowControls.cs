using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace WebJku
{
    internal sealed class FlatInputPanel : RoundedSurface
    {
        private Color _normalColor;

        internal FlatInputPanel(Color borderColor)
            : this(borderColor, new Padding(9, 6, 9, 5)) { }

        internal FlatInputPanel(Color borderColor, Padding padding)
        {
            StrokeColor = borderColor;
            CornerRadius = 4;
            BackColor = DashboardTheme.Field;
            _normalColor = BackColor;
            Padding = padding;
        }

        protected override void OnEnabledChanged(EventArgs args)
        {
            if (!Enabled) { _normalColor = BackColor; BackColor = DashboardTheme.Canvas; }
            else BackColor = _normalColor;
            base.OnEnabledChanged(args);
            Invalidate();
        }
    }

    // Keep native control behavior and accessibility; paint only the light
    // Win32 drop-down button and checkbox glyph using the preview palette.
    internal sealed class FluentComboBox : ComboBox
    {
        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            NativeMethods.ApplyDarkControlTheme(Handle);
        }

        protected override void WndProc(ref Message m)
        {
            base.WndProc(ref m);
            if (!IsHandleCreated || SystemInformation.HighContrast || Width < 24 || Height < 8) return;
            if (m.Msg == 0x000F)
            {
                using (var g = Graphics.FromHwnd(Handle)) PaintField(g);
            }
            else if ((m.Msg == 0x0317 || m.Msg == 0x0318) && m.WParam != IntPtr.Zero)
            {
                using (var g = Graphics.FromHdc(m.WParam)) PaintField(g);
            }
        }

        private void PaintField(Graphics g)
        {
            var ink = Enabled ? DashboardTheme.Ink : DashboardTheme.Muted;
            using (var brush = new SolidBrush(DashboardTheme.Field)) g.FillRectangle(brush, ClientRectangle);
            int w = Math.Max(18, SystemInformation.VerticalScrollBarWidth);
            TextRenderer.DrawText(g, Text, Font, new Rectangle(3, 0, Math.Max(1, Width - w - 5), Height), ink,
                TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis | TextFormatFlags.NoPrefix);
            using (var pen = new Pen(Enabled ? DashboardTheme.Muted : DashboardTheme.Border, 1.3f))
            {
                int x = Width - w / 2 - 1, y = Height / 2;
                g.SmoothingMode = System.Drawing.Drawing2D.SmoothingMode.AntiAlias;
                g.DrawLines(pen, new[] { new Point(x - 3, y - 2), new Point(x, y + 1), new Point(x + 3, y - 2) });
            }
            if (Focused && ShowFocusCues)
                using (var pen = new Pen(DashboardTheme.Accent)) g.DrawLine(pen, 1, Height - 1, Width - 2, Height - 1);
        }
    }

    internal sealed class FluentCheckBox : CheckBox
    {
        internal FluentCheckBox()
        {
            SetStyle(ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer, true);
        }
        protected override void OnPaint(PaintEventArgs e)
        {
            if (SystemInformation.HighContrast) { base.OnPaint(e); return; }
            e.Graphics.Clear(BackColor);
            int size = Math.Min(18, Height - 2);
            if (size < 4) return;
            var box = new Rectangle(1, (Height - size) / 2, size - 1, size - 1);
            var ink = Enabled ? ForeColor : DashboardTheme.Muted;
            DashboardTheme.PaintRounded(e.Graphics, box, 3, Checked ? DashboardTheme.Accent : DashboardTheme.Field,
                Checked ? DashboardTheme.Accent : DashboardTheme.Border);
            if (Checked)
            {
                using (var pen = new Pen(DashboardTheme.AccentText, 1.7f))
                    e.Graphics.DrawLines(pen, new[] { new Point(box.Left + 3, box.Top + size / 2), new Point(box.Left + size / 2 - 1, box.Bottom - 4), new Point(box.Right - 3, box.Top + 4) });
            }
            var bounds = new Rectangle(size + 6, 0, Math.Max(0, Width - size - 6), Height);
            TextRenderer.DrawText(e.Graphics, Text, Font, bounds, ink, TextFormatFlags.Left | TextFormatFlags.VerticalCenter | TextFormatFlags.SingleLine | TextFormatFlags.EndEllipsis);
            if (Focused && ShowFocusCues) ControlPaint.DrawFocusRectangle(e.Graphics, bounds, ink, BackColor);
        }
        public override Size GetPreferredSize(Size proposedSize)
        {
            var size = base.GetPreferredSize(proposedSize);
            return new Size(size.Width + 5, size.Height);
        }
    }

    internal sealed class FluentDataGridView : DataGridView
    {
        protected override void OnHandleCreated(EventArgs e)
        {
            base.OnHandleCreated(e);
            NativeMethods.ApplyDarkControlTheme(Handle);
            foreach (Control control in Controls)
                if (control is ScrollBar)
                {
                    if (control.IsHandleCreated) NativeMethods.ApplyDarkControlTheme(control.Handle);
                    control.HandleCreated += OnScrollHandleCreated;
                }
        }
        protected override void OnHandleDestroyed(EventArgs e)
        {
            foreach (Control control in Controls) if (control is ScrollBar) control.HandleCreated -= OnScrollHandleCreated;
            base.OnHandleDestroyed(e);
        }
        private static void OnScrollHandleCreated(object sender, EventArgs e)
        {
            NativeMethods.ApplyDarkControlTheme(((Control)sender).Handle);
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

        [DllImport("uxtheme.dll", CharSet = CharSet.Unicode)]
        private static extern int SetWindowTheme(IntPtr handle, string subAppName, string subIdList);

        internal static void ApplyDarkControlTheme(IntPtr handle)
        {
            if (SystemInformation.HighContrast) return;
            try { SetWindowTheme(handle, "DarkMode_Explorer", null); }
            catch (DllNotFoundException) { }
            catch (EntryPointNotFoundException) { }
        }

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
