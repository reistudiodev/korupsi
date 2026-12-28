import { useEffect, useState } from 'react';
import { Dimensions, Keyboard, Platform, View } from 'react-native';

/**
 * How much of `view` the keyboard covers. The chat sits above the tab bar
 * and the home indicator, so only the overlap is lifted, on both platforms.
 */
export function useKeyboardInset(view: React.RefObject<React.ComponentRef<typeof View> | null>) {
  const [inset, setInset] = useState(0);
  useEffect(() => {
    const ios = Platform.OS === 'ios';
    const show = Keyboard.addListener(ios ? 'keyboardWillShow' : 'keyboardDidShow', (e) => {
      view.current?.measureInWindow((_x, y, _w, h) => {
        const below = Dimensions.get('window').height - (y + h);
        setInset(Math.max(0, e.endCoordinates.height - below));
      });
    });
    const hide = Keyboard.addListener(ios ? 'keyboardWillHide' : 'keyboardDidHide', () => setInset(0));
    return () => { show.remove(); hide.remove(); };
  }, [view]);
  return inset;
}
