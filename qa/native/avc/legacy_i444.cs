// Offline reference for v0.3.5 only. Never linked into an application target.
using System;
using System.IO;
using System.Windows.Forms;
using Microsoft.Web.WebView2.Core;
using Microsoft.Web.WebView2.WinForms;

class LegacyI444 {
    private const string Url = "https://hu-legacy.test/index.html";

    [STAThread]
    static int Main() {
        string root = Path.GetDirectoryName(typeof(LegacyI444).Assembly.Location);
        if (Environment.GetEnvironmentVariable("HU_QA_AVC_PATH") != root)
            return 2;
        Application.EnableVisualStyles();
        int status = 1;
        using (var dialog = new Form())
        using (var view = new WebView2())
        using (var timeout = new Timer()) {
            timeout.Interval = 20000;
            timeout.Tick += (s, e) => { Console.WriteLine("Timed out"); dialog.Close(); };
            dialog.Controls.Add(view);
            view.Dock = DockStyle.Fill;
            dialog.Shown += async (s,e) => {
                try {
                    timeout.Start();
                    var opts = new CoreWebView2EnvironmentOptions(
                        "--disable-background-networking --disable-component-update --disable-sync --no-first-run");
                    var env = await CoreWebView2Environment.CreateAsync(null, Path.Combine(root, "profile"), opts);
                    await view.EnsureCoreWebView2Async(env);
                    Console.WriteLine("WebView2 " + env.BrowserVersionString);
                    var core = view.CoreWebView2;
                    core.Settings.AreDevToolsEnabled = false;
                    core.SetVirtualHostNameToFolderMapping("hu-legacy.test", Path.Combine(root, "site"),
                        CoreWebView2HostResourceAccessKind.Deny);
                    core.NavigationStarting += (src,arg) => { arg.Cancel = arg.Uri != Url; };
                    core.WebMessageReceived += (src,arg) => {
                        if (arg.Source != Url) return;
                        string data = arg.TryGetWebMessageAsString();
                        if (data.StartsWith("{")) {
                            File.WriteAllText(Path.Combine(root, "pixels.json"), data);
                            Console.WriteLine("1 passed");
                            status = 0;
                        } else {
                            Console.WriteLine(data);
                        }
                        dialog.BeginInvoke((Action)dialog.Close);
                    };
                    core.Navigate(Url);
                } catch (Exception ex) {
                    Console.WriteLine(ex.ToString());
                    dialog.Close();
                }
            };
            Application.Run(dialog);
        }
        return status;
    }
}
