import { Box, VStack, Heading, List, ListItem, Text, Avatar, Flex, Badge, useDisclosure, Modal, ModalOverlay, ModalContent, ModalHeader, ModalBody, ModalCloseButton, Button, Input, useToast, AlertDialog, AlertDialogBody, AlertDialogFooter, AlertDialogHeader, AlertDialogContent, AlertDialogOverlay } from '@chakra-ui/react';
import { keyframes } from '@emotion/react';
import { useChatContext } from '../context/ChatContext';
import { useState, useRef } from 'react';
import { useTheme } from '../context/ThemeContext';

// Animasyon tanımları
const fadeInUp = keyframes`
  from { opacity: 0; transform: translateY(10px); }
  to { opacity: 1; transform: translateY(0); }
`;

const pulse = keyframes`
  0% { transform: scale(1); }
  50% { transform: scale(1.05); }
  100% { transform: scale(1); }
`;

export default function UserList() {
  const { users, username: currentUser, avatars, setAvatar, logout } = useChatContext();
  const { isDark } = useTheme();
  const { isOpen, onOpen, onClose } = useDisclosure();
  const { 
    isOpen: isLogoutAlertOpen, 
    onOpen: onLogoutAlertOpen, 
    onClose: onLogoutAlertClose 
  } = useDisclosure();
  const fileInputRef = useRef(null);
  const cancelRef = useRef(null);
  const toast = useToast();
  const [isUploading, setIsUploading] = useState(false);
  
  const handleUserClick = (user) => {
    if (user === currentUser) {
      onOpen();
    }
    // Diğer kullanıcılara tıklandığında bir şey yapma
  };

  const handleProfilePictureClick = () => {
    fileInputRef.current.click();
  };

  // Seçilen resmi tarayıcıda 128 px'e küçültüp data URL'e çevirir. Avatar
  // sunucuya aynı TCP kanalından gider; küçük olması için JPEG kullanılır.
  const fileToAvatarDataUrl = (file) => {
    return new Promise((resolve, reject) => {
      const objectUrl = URL.createObjectURL(file);
      const image = new Image();
      image.onload = () => {
        const max = 128;
        const scale = Math.min(1, max / Math.max(image.width, image.height));
        const width = Math.max(1, Math.round(image.width * scale));
        const height = Math.max(1, Math.round(image.height * scale));
        const canvas = document.createElement('canvas');
        canvas.width = width;
        canvas.height = height;
        const context = canvas.getContext('2d');
        context.fillStyle = '#ffffff';
        context.fillRect(0, 0, width, height);
        context.drawImage(image, 0, 0, width, height);
        URL.revokeObjectURL(objectUrl);
        resolve(canvas.toDataURL('image/jpeg', 0.8));
      };
      image.onerror = () => {
        URL.revokeObjectURL(objectUrl);
        reject(new Error('Resim okunamadı.'));
      };
      image.src = objectUrl;
    });
  };

const handleFileChange = async (e) => {
  const file = e.target.files[0];
  if (!file) return;

  // Dosya tipini kontrol et
  if (!file.type.includes('image/')) {
    toast({
      title: "Hata",
      description: "Lütfen bir resim dosyası seçin.",
      status: "error",
      duration: 3000,
      isClosable: true,
    });
    return;
  }

  setIsUploading(true);
  
  try {
    // Resmi küçült, data URL'e çevir ve sunucuya gönder.
    const dataUrl = await fileToAvatarDataUrl(file);
    if (dataUrl.length > 60000) {
      throw new Error('Seçilen resim çok büyük, daha küçük bir fotoğraf deneyin.');
    }

    await setAvatar(dataUrl);

    toast({
      title: "Başarılı",
      description: "Profil fotoğrafınız güncellendi.",
      status: "success",
      duration: 3000,
      isClosable: true,
    });

    onClose();
  } catch (error) {
    console.error('Yükleme hatası:', error);
    toast({
      title: "Hata",
      description: error.message || "Profil fotoğrafı yüklenirken bir hata oluştu.",
      status: "error",
      duration: 5000,
      isClosable: true,
    });
  } finally {
    setIsUploading(false);
  }
};
  const handleLogout = async () => {
    try {
      // Bağlantıyı kapatır; isConnected false olunca uygulama giriş ekranını gösterir.
      await logout();

      localStorage.removeItem('chatToken');
      sessionStorage.removeItem('chatUser');
      
      toast({
        title: "Çıkış Yapıldı",
        description: "Başarıyla çıkış yaptınız.",
        status: "success",
        duration: 3000,
        isClosable: true,
      });
    } catch (error) {
      console.error('Çıkış hatası:', error);
      toast({
        title: "Hata",
        description: "Çıkış yapılırken bir hata oluştu.",
        status: "error",
        duration: 3000,
        isClosable: true,
      });
    } finally {
      onLogoutAlertClose();
      onClose();
    }
  };

  return (
    <Box h="100%" p={4}>
      <VStack align="stretch" spacing={4}>
        <Heading size="md" color="text-primary">Kullanıcılar</Heading>
        
        <Box overflowY="auto" flex="1">
          <List spacing={2}>
            {users.map((user) => (
              <ListItem
                key={user}
                p={2}
                borderRadius="md"
                cursor={user === currentUser ? "pointer" : "default"}
                _hover={{
                  bg: user === currentUser ? (isDark ? "gray.600" : "gray.100") : "transparent",
                  transform: user === currentUser ? "translateX(5px)" : "none"
                }}
                onClick={() => handleUserClick(user)}
                sx={{
                  animation: `${fadeInUp} 0.3s ease-out`,
                  transition: 'all 0.2s ease',
                }}
              >
                <Flex align="center">
                  <Avatar 
                    size="sm" 
                    name={user} 
                    mr={2} 
                    src={avatars[user]} 
                  />
                  <Box>
                    <Text fontWeight={user === currentUser ? 'bold' : 'normal'}>
                      {user}
                    </Text>
                    {user === currentUser && (
                      <Badge colorScheme="green" fontSize="xs">Siz</Badge>
                    )}
                  </Box>
                </Flex>
              </ListItem>
            ))}
          </List>
        </Box>
      </VStack>

      {/* Gizli dosya giriş alanı */}
      <Input 
        type="file" 
        accept="image/*" 
        ref={fileInputRef} 
        display="none" 
        onChange={handleFileChange}
      />

      {/* Kullanıcı Ayarları Modal */}
      <Modal isOpen={isOpen} onClose={onClose}>
        <ModalOverlay />
        <ModalContent bg="bg-sidebar" color="text-primary">
          <ModalHeader>Kullanıcı Ayarları</ModalHeader>
          <ModalCloseButton />
          <ModalBody pb={6}>
            <VStack spacing={4} align="stretch">
              <Text>Profil ayarlarınızı buradan değiştirebilirsiniz.</Text>
              {/* Buraya ayar seçenekleri eklenebilir */}
              <Button 
                colorScheme="blue" 
                size="md" 
                onClick={handleProfilePictureClick}
                isLoading={isUploading}
                loadingText="Yükleniyor..."
              >
                Profil Fotoğrafını Değiştir
              </Button>
              <Button 
                colorScheme="red" 
                size="md" 
                variant="outline"
                onClick={onLogoutAlertOpen}
              >
                Çıkış Yap
              </Button>
            </VStack>
          </ModalBody>
        </ModalContent>
      </Modal>

      {/* Çıkış onay dialog'u */}
      <AlertDialog
        isOpen={isLogoutAlertOpen}
        leastDestructiveRef={cancelRef}
        onClose={onLogoutAlertClose}
      >
        <AlertDialogOverlay>
          <AlertDialogContent bg="bg-sidebar" color="text-primary">
            <AlertDialogHeader fontSize="lg" fontWeight="bold">
              Çıkış Yap
            </AlertDialogHeader>

            <AlertDialogBody>
              Çıkış yapmak istediğinize emin misiniz?
            </AlertDialogBody>

            <AlertDialogFooter>
              <Button ref={cancelRef} onClick={onLogoutAlertClose}>
                İptal
              </Button>
              <Button colorScheme="red" onClick={handleLogout} ml={3}>
                Çıkış Yap
              </Button>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialogOverlay>
      </AlertDialog>
    </Box>
  );
}