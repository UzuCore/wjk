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
