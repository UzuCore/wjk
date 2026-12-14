using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace WebJku
{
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
