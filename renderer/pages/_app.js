import '../styles/globals.css';
import { ChakraProvider } from '@chakra-ui/react';
import { ChatProvider } from '../context/ChatContext';
import { theme, ThemeProvider } from '../context/ThemeContext';

function MyApp({ Component, pageProps }) {
  return (
    <ChakraProvider theme={theme}>
      <ThemeProvider>
        <ChatProvider>
          <Component {...pageProps} />
        </ChatProvider>
      </ThemeProvider>
    </ChakraProvider>
  );
}

export default MyApp;
