import { Box, Flex } from '@chakra-ui/react';
import LoginForm from '../components/LoginForm';
import ChatArea from '../components/ChatArea';
import RoomList from '../components/RoomList';
import UserList from '../components/UserList';
import { useChatContext } from '../context/ChatContext';
import { useTheme } from '../context/ThemeContext';

export default function Home() {
  // Hook'lar koşullu return'den ÖNCE, her render'da aynı sırada çağrılmalı.
  const { isConnected } = useChatContext();
  const { isDark, toggleTheme } = useTheme();

  if (!isConnected) {
    return <LoginForm />;
  }

  return (
    <Flex h="100vh" overflow="hidden" bg="bg-app">
      <Box w="250px" bg="bg-sidebar" borderRight="1px" borderColor="border-color" overflow="auto">
        <RoomList />
      </Box>
      <Box flex="1" display="flex" flexDirection="column" bg="bg-app">
        <ChatArea toggleTheme={toggleTheme} isDark={isDark} />
      </Box>
      <Box w="250px" bg="bg-sidebar" borderLeft="1px" borderColor="border-color" overflow="auto">
        <UserList />
      </Box>
    </Flex>
  );
}
