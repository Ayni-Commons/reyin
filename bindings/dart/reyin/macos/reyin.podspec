Pod::Spec.new do |s|
  s.name             = 'reyin'
  s.version          = '0.1.0-alpha.2'
  s.summary          = 'Reyin Flutter plugin'
  s.description      = 'The full Reyin printing API: USB/BLE/SPP/NSD host backends, renderer, templates, QR, IPP server and sync.'
  s.homepage         = 'https://github.com/Ayni-Commons/reyin'
  s.license          = { :type => 'MIT OR Apache-2.0', :file => '../LICENSE' }
  s.author           = { 'reyin' => 'reyin@example.com' }
  s.source           = { :path => '.' }
  s.source_files     = 'Classes/**/*'
  s.vendored_frameworks = 'reyin_dart.framework'
  s.preserve_paths = 'reyin_dart.framework/**'
  s.dependency 'FlutterMacOS'
  s.platform = :osx, '12.0'
  s.pod_target_xcconfig = { 'DEFINES_MODULE' => 'YES' }
end
