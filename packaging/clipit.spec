Name: clipit
Version: %{appversion}
Release: 1
Summary: Local clipboard manager for COSMIC
License: MIT
Requires: libxkbcommon, wayland-libs, fontconfig, freetype, glibc >= %{glibc_min}
AutoReqProv: no
%global debug_package %{nil}
%global __os_install_post %{nil}
%description
A local clipboard history applet for the COSMIC panel.
%install
cp -a %{staged}/usr %{buildroot}/
%files
/usr/bin/clipit
/usr/share/applications/dev.clipit.Clipit.desktop
/usr/share/licenses/clipit/LICENSE
