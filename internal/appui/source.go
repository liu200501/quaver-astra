package appui

import (
	"github.com/Team-Quaver/quaver-astra/internal/backend"

	"github.com/egoist/mygo/ui"
)

// sodaDailyState 是汽水首页「每日推荐」队列（官方 feed/song-tab）。
type sodaDailyState struct {
	loaded  bool
	loading bool
	list    songListState
	err     string
}

// sodaNavItems 是汽水源的顶部导航。框架阶段先列出已可用的入口：
// 首页（推荐占位）、搜索、我喜欢与歌单（占位），QQ 独占项不出现。
var sodaNavItems = []navItem{
	{"/", "home", "首页"},
	{"/search", "search", "搜索"},
	{"/liked", "heart", "我喜欢"},
	{"/playlists", "list", "歌单"},
}

// navItemsFor 返回当前源的导航集合。
func navItemsFor(source string) []navItem {
	if source == backend.SourceSoda {
		return sodaNavItems
	}
	return navItems
}

// currentNavItems 供顶栏与测试读取当前源应显示的导航。
func (a *App) currentNavItems() []navItem {
	return navItemsFor(backend.Source(a.Conf))
}

// isQQOnlyRoute 报告路由是否是 QQ 独占功能，汽水源下应隐藏/拦截。
func isQQOnlyRoute(path string) bool {
	switch path {
	case "/cloud", "/guess", "/daily", "/login/qq-quick":
		return true
	}
	return false
}

// baseForSource 计算切到 target 源后 Client 应使用的 Base。
// 抽成纯函数便于单测；QQ 用启动时记下的内嵌后端地址，汽水按配置/QQ 端口推导。
func baseForSource(cfg interface{ String(string, string) string }, qqBase, target string) string {
	if target == backend.SourceSoda {
		return backend.SodaBase(cfg, qqBase)
	}
	return qqBase
}

// switchSource 在运行时切换音乐源，无需重启。
// 调用方需保证在 UI 线程（a.update）里执行；bridge 拉起有短暂探测，放在
// 后台 goroutine，完成后再切回 UI 线程更新状态。
func (a *App) switchSource(target string) {
	if target != backend.SourceQQ && target != backend.SourceSoda {
		return
	}
	if backend.Source(a.Conf) == target {
		return
	}
	a.sourceOpen = false

	// 先停播并清空队列：正在播放的流属于旧源，继续播会串源。
	a.PL.Pause()
	a.PL.ClearQueue()
	a.PL.StopRadio()

	// 持久化，并改 Client.Base（Player 的 adapter 持有同一指针，自动生效）。
	a.Conf.Set(backend.SourceConfigKey, target)
	a.API.Base = baseForSource(a.Conf, a.qqBase, target)

	// 作废各源相关的页面缓存，避免显示上一个源的残留数据。
	a.home = homeState{}
	a.sodaDaily = sodaDailyState{}
	a.search = searchState{}
	a.searchHint = searchHintState{}
	a.favLists = favListsState{}
	a.profile = profileState{}
	a.cloud = cloudState{}
	a.playlist = map[int64]*playlistState{}
	a.singers = map[string]*singerState{}
	a.albums = map[string]*albumState{}
	a.toplists = map[int64]*toplistState{}
	a.searchOpen = false
	a.npOpen = false
	a.queueOpen = false

	// 汽水源按需拉起 bridge；切回 QQ 停掉本进程拉起的那一个。
	// 阻塞的探测/拉起放后台，bridge 字段的读写一律回 UI 线程，避免竞争。
	if target == backend.SourceQQ {
		a.sodaBridge.Close()
		a.sodaBridge = nil
		a.PL.RefreshUser()
	} else {
		go func() {
			if backend.ProbeSoda(a.API.Base).Bridge {
				return
			}
			bridge, err := backend.StartSodaBridge(a.Conf, a.qqBase)
			if err != nil {
				a.update(func() { a.pendingToast = "汽水 bridge 启动失败：" + err.Error() })
				return
			}
			a.update(func() {
				a.sodaBridge = bridge
				a.PL.RefreshUser()
				a.invalidate()
			})
		}()
	}

	// 立即回到新源首页，避免停在 QQ 独占路由上。
	a.Router.Replace("/")
	a.invalidate()
}

// sourceSwitcher 画在顶栏左上角：显示当前源，点击弹出二选一切换。
func (a *App) sourceSwitcher(c *ui.Context, t *ui.Theme) {
	source := backend.Source(a.Conf)
	label := "QQ 音乐"
	if source == backend.SourceSoda {
		label = "汽水音乐"
	}
	root := ui.Column(c).Gap(4)
	root.Children(func() {
		b := ui.ButtonBase(c).Padding(4, 9).Radius(8).Transition(hoverFade)
		b.Children(func() {
			ui.Row(c).AlignItems(ui.Center).Gap(5).Children(func() {
				ui.Icon(c, Icons["note"]).FontSize(fz(13)).TextColor(t.Accent)
				ui.Text(c, label).FontSize(fz(12)).FontWeight(700)
			})
		})
		b.Tooltip("切换音乐源")
		b.Label("切换音乐源")
		if b.Hovered() {
			b.Background(t.SurfaceHover)
		}
		if b.Clicked() {
			a.sourceOpen = !a.sourceOpen
		}
		if a.sourceOpen {
			a.sourceMenu(c, t, source)
		}
	})
}

// ensureSodaDaily 后台拉取汽水个性化推荐队列（官方 feed/song-tab）。
func (a *App) ensureSodaDaily() {
	st := &a.sodaDaily
	if st.loaded || st.loading {
		return
	}
	st.loading = true
	go func() {
		daily, err := a.API.RecommendDaily()
		a.update(func() {
			st.loading = false
			st.loaded = true
			if err != nil {
				st.err = err.Error()
				return
			}
			st.err = ""
			st.list.songs = toPlayerSongs(daily.Songs)
			st.list.loaded = true
		})
	}()
}

// sodaDailyView 画「每日推荐」：标题 + 播放全部 + 横向歌曲列表。
func (a *App) sodaDailyView(c *ui.Context) ui.Element {
	t := c.Theme()
	a.ensureSodaDaily()
	st := &a.sodaDaily
	panel := ui.Column(c).FillWidth().Gap(10).Padding(14).Radius(16).Background(t.Surface).Border(1, t.Border)
	panel.Children(func() {
		ui.Row(c).FillWidth().AlignItems(ui.Center).Gap(8).Children(func() {
			ui.Column(c).Grow(1).Children(func() {
				ui.Text(c, "每日推荐").FontSize(fz(15)).FontWeight(800)
				ui.Text(c, "根据你的听歌习惯推荐").FontSize(fz(11.5)).TextColor(t.TextMuted)
			})
			if len(st.list.songs) > 0 {
				linkButton(c, "播放全部", func() { a.playListNow(st.list.songs, 0) })
			}
		})
		if st.loading && len(st.list.songs) == 0 {
			ui.Column(c).FillWidth().Center().Padding(20).Children(func() { ui.Spinner(c) })
			return
		}
		if len(st.list.songs) == 0 {
			msg := st.err
			if msg == "" {
				msg = "暂时没有推荐"
			}
			ui.Text(c, msg).FontSize(fz(12.5)).TextColor(t.TextMuted).Padding(12)
			return
		}
		a.songList(c, &st.list, nil, func(i int) { a.playListNow(st.list.songs, i) })
	})
	return panel
}

// sodaHomeView 是汽水源首页：每日推荐 + 新歌速递 + 推荐歌单，
// 不显示 QQ 独占的无限电台 / AI 歌单 / 排行榜。
func (a *App) sodaHomeView(c *ui.Context) {
	st := &a.home
	a.ensureHome()

	root := a.pageEnter(c, ui.Box(c).Fill())
	var items []homeNavItem
	root.Children(func() {
		ui.Scroll(c).Fill().Padding(24, 28, 30, 28).Gap(28).
			TrackScroll(&st.scroll).Children(func() {
			a.homeHeader(c)

			daily := a.sodaDailyView(c)
			news := a.homeNewSongs(c, st)
			recs := a.homeRecommendations(c, st)
			items = []homeNavItem{
				{label: "每日推荐", anchor: daily, top: true},
				{label: "新歌速递", anchor: news},
				{label: "推荐歌单", anchor: recs},
			}
		})
		a.homeQuickNav(c, items, a.homeActiveSection(items))
	})
}

// sodaPlaceholder 是汽水源尚未接通的页面占位。搜索、播放、歌词、扫码登录、
// 我喜欢、首页推荐均已接真实能力。
func (a *App) sodaPlaceholder(c *ui.Context, message string) {
	t := c.Theme()
	a.pageEnter(c, ui.Column(c).Fill().Center().Gap(10)).Children(func() {
		ui.Icon(c, Icons["note"]).FontSize(fz(40)).TextColor(t.Accent.Alpha(0.5))
		ui.Text(c, "汽水音乐").FontSize(fz(20)).FontWeight(800)
		ui.Text(c, message).FontSize(fz(12.5)).TextColor(t.TextMuted).MaxLines(2)
	})
}

func (a *App) sourceMenu(c *ui.Context, t *ui.Theme, current string) {
	ui.Box(c).Background(t.Surface).Border(1, t.Border).Radius(10).Padding(4).Shadow(0, 6, 18, 0, ui.RGBA(0, 0, 0, 0.16)).Children(func() {
		for _, s := range []struct{ key, label string }{
			{backend.SourceQQ, "QQ 音乐"},
			{backend.SourceSoda, "汽水音乐"},
		} {
			s := s
			item := ui.ButtonBase(c).FillWidth().Padding(7, 12).Radius(7).Transition(hoverFade)
			item.Children(func() {
				ui.Text(c, s.label).FontSize(fz(12.5))
			})
			if s.key == current {
				item.Background(t.Accent.Alpha(0.12))
				item.TextColor(t.Accent)
			} else if item.Hovered() {
				item.Background(t.SurfaceHover)
			}
			if item.Clicked() {
				a.switchSource(s.key)
			}
		}
	})
}
