using System;
using System.Threading;
using System.Windows.Forms;

namespace WebJku
{
    internal static class Program
    {
        [STAThread]
        private static void Main()
        {
            bool created;
            using (var mutex = new Mutex(true, @"Local\webjku-ui", out created))
            {
                if (!created)
                {
                    MessageBox.Show("웹쫀쿠 UI가 이미 실행 중입니다.", "웹쫀쿠 UI",
                        MessageBoxButtons.OK, MessageBoxIcon.Information);
                    return;
                }

                Application.EnableVisualStyles();
                Application.SetCompatibleTextRenderingDefault(false);
                Application.Run(new MainForm());
            }
        }
    }
}
