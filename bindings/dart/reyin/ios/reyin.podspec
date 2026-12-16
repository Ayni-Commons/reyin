Pod::Spec.new do |s|
  s.name             = 'reyin'
  s.version          = '0.1.0-alpha.3'
  s.summary          = 'Reyin Flutter plugin'
  s.description      = 'The full Reyin printing API: host USB/BLE/SPP/NSD backends, renderer, templates, QR, IPP server and sync.'
  s.homepage         = 'https://github.com/Ayni-Commons/reyin'
  s.license          = { :type => 'MIT OR Apache-2.0', :file => '../LICENSE' }
  s.author           = { 'reyin' => 'reyin@example.com' }
  s.source           = { :path => '.' }
  s.source_files     = 'Classes/**/*'
  s.vendored_frameworks = 'reyin_dart.xcframework'
  s.preserve_paths = 'reyin_dart.xcframework/**'
  s.dependency 'Flutter'
  s.platform = :ios, '15.0'
  # The XCFramework has arm64 slices only (device and Apple-silicon simulator).
  s.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES', 'EXCLUDED_ARCHS[sdk=iphonesimulator*]' => 'x86_64' }
  s.user_target_xcconfig = { 'EXCLUDED_ARCHS[sdk=iphonesimulator*]' => 'x86_64' }
end
