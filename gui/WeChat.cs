// Built with the .NET Framework compiler supplied by Windows. Only this
// optional, short-lived process loads the installed Edge WebView2 runtime.
using System;
using System.IO;
using System.Windows.Forms;
using Microsoft.Web.WebView2.WinForms;

class WeChat : Form {
    const string Origin = "https://webvpn.szut.edu.cn/";
    const string Login = Origin + "https/77726476706e69737468656265737421f3f652d2342a7d44300d8db9d6562d/cas/login?service=https%3A%2F%2Fwebvpn.szut.edu.cn%2Flogin%3Fcas_login%3Dtrue";
    const string Ticket = "wengine_vpn_ticketwebvpn_szut_edu_cn";
    readonly WebView2 view = new WebView2 { Dock = DockStyle.Fill };
    readonly Button confirm = new Button { Dock = DockStyle.Bottom, Height = 46, Text = "已扫码登录，验证会话", Enabled = false };
    readonly bool smoke;

    WeChat(bool test) {
        smoke = test;
        Width = 980;
        Height = 800;
        Text = "szut-link · 微信扫码";
        Controls.Add(view);
        Controls.Add(confirm);
        confirm.Click += async delegate {
            try {
                var cookies = await view.CoreWebView2.CookieManager.GetCookiesAsync(Origin);
                foreach (var cookie in cookies) {
                    if (cookie.Name == Ticket && cookie.Domain.TrimStart('.') == "webvpn.szut.edu.cn") {
                        Console.WriteLine(Ticket + "=" + cookie.Value);
                        Environment.ExitCode = 0;
                        Close();
                        return;
                    }
                }
                Text = "尚未登录，请在手机确认后重试";
            } catch { Close(); }
        };
    }

    protected override async void OnShown(EventArgs e) {
        base.OnShown(e);
        try {
            view.CreationProperties = new CoreWebView2CreationProperties {
                IsInPrivateModeEnabled = true,
                UserDataFolder = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),"szut-link","WebView")
            };
            await view.EnsureCoreWebView2Async();
            if (smoke) { Environment.ExitCode=0; Close(); return; }
            view.NavigationCompleted += async delegate {
                try {
                    if (view.Source.AbsoluteUri == Login)
                        await view.ExecuteScriptAsync("document.getElementById('wxFrame')?.click()");
                    confirm.Enabled = true;
                } catch { Close(); }
            };
            view.Source = new Uri(Login);
        } catch { Close(); }
    }

    [STAThread]
    static void Main(string[] args) {
        Environment.ExitCode = 1;
        bool test = args.Length == 1 && args[0] == "--smoke";
        if (!test && !Console.IsOutputRedirected) return;
        Application.EnableVisualStyles();
        Application.Run(new WeChat(test));
    }
}
