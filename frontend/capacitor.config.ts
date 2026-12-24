import type { CapacitorConfig } from '@capacitor/cli';

const config: CapacitorConfig = {
  appId: 'io.github.localperson7.nexusmedia',
  appName: 'Untitled Media',
  webDir: 'dist',
  server: {
    androidScheme: 'https',
  },
  android: {
    allowMixedContent: false,
    backgroundColor: '#0b0c0e',
  },
  plugins: {
    StatusBar: {
      style: 'DARK',
      backgroundColor: '#0b0c0e',
      overlaysWebView: false,
    },
    Keyboard: {
      resize: 'body',
      resizeOnFullScreen: true,
    },
  },
};

export default config;
