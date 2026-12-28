Pod::Spec.new do |s|
  s.name           = 'KorupsiLive'
  s.version        = '1.0.0'
  s.summary        = 'Live Activities for a running Claude turn'
  s.description    = 'Starts, updates and ends the Korupsi turn Live Activity.'
  s.license        = 'MIT'
  s.author         = 'Korupsi'
  s.homepage       = 'https://reistudio.dev'
  s.platforms      = { :ios => '16.4' }
  s.swift_version  = '5.9'
  s.source         = { git: '' }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'

  s.source_files = '**/*.{h,m,swift}'
  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    'SWIFT_COMPILATION_MODE' => 'wholemodule'
  }
end
