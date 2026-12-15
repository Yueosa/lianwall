# LianWall 6.0.4

发布日期：2026-12-15

修复登录初期 Wayland 初始化超时后必须重启 daemon 的问题。启动播放最多延迟重试三次，手动选择优先；后续图片和视频请求可自动回收并重建退出的原生播放线程。

配套 GUI 2.0.3。Arch Linux 用户可通过 lianwalld-bin 和 lianwall-bin 更新。
